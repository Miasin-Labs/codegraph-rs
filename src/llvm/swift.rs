//! A Swift file's LLVM IR: the file compiled as the primary file of its module by `swiftc
//! -frontend -emit-irgen` (IR before LLVM's passes, so an `async` function is still one body).
//! The module's sources and flags come from SwiftPM's build manifest (`.build/debug.yaml`, the
//! native build system's), else from the package layout, else the file and the Swift files
//! beside it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use regex::Regex;

use super::compile::resolve;
use super::{LlvmError, Selector, run_captured, swift_graph_from_ir, within};
use crate::flow::FlowGraph;

/// How long one `swiftc` run may take.
const SWIFTC_BUDGET: Duration = Duration::from_secs(600);

/// Where a [`SwiftCommand`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// SwiftPM's build manifest: the module exactly as the build compiles it.
    Manifest,
    /// A SwiftPM target directory, its flags guessed (the package is not built).
    Package,
    /// No package: the file with the Swift files beside it, or alone.
    Loose,
}

/// How a Swift module is compiled: its sources as the build spells them (relative to
/// `directory`) and the frontend flags that shape its code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwiftCommand {
    pub directory: PathBuf,
    pub sources: Vec<String>,
    pub args: Vec<String>,
    pub origin: Origin,
}

/// The raw graph of the Swift function `target` selects in `file`, compiled with its module.
/// The module cache goes under `project_root`'s `.codegraph/swift/`, never the build's.
pub fn swift_cfg(
    project_root: &Path,
    file: &Path,
    target: &Selector,
    deadline: Option<Instant>,
) -> Result<FlowGraph, LlvmError> {
    let file = std::fs::canonicalize(file)
        .map_err(|error| LlvmError::Tool(format!("cannot read {}: {error}", file.display())))?;
    let ir = compiled(project_root, &file, deadline)?;
    swift_graph_from_ir(&ir, &file, target)
}

/// A file as it is on disk: its size and modification time.
type Stamp = (u64, Option<SystemTime>);

/// The IR of `file`, compiled once per content within the process: a statement asking for
/// many functions of one file (`complexity()` over every function) compiles it once, and a
/// file that does not compile here (an Apple SDK import on Linux) fails once. The last
/// successful IR is kept, every failure.
fn compiled(
    project_root: &Path,
    file: &Path,
    deadline: Option<Instant>,
) -> Result<Arc<str>, LlvmError> {
    type Compiled = HashMap<PathBuf, (Stamp, Result<Arc<str>, LlvmError>)>;
    static CACHE: LazyLock<Mutex<Compiled>> = LazyLock::new(Mutex::default);
    let stamp: Stamp = std::fs::metadata(file)
        .map(|meta| (meta.len(), meta.modified().ok()))
        .unwrap_or((0, None));
    let lock = || {
        CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    if let Some((seen, result)) = lock().get(file)
        && *seen == stamp
    {
        return result.clone();
    }
    let result = compile(project_root, file, deadline);
    // A tool that is missing or ran out of time may do better next time.
    if !matches!(result, Err(LlvmError::Tool(_))) {
        let mut cache = lock();
        if result.is_ok() {
            cache.retain(|_, (_, kept)| kept.is_err());
        }
        cache.insert(file.to_path_buf(), (stamp, result.clone()));
    }
    result
}

fn compile(
    project_root: &Path,
    file: &Path,
    deadline: Option<Instant>,
) -> Result<Arc<str>, LlvmError> {
    let cache = crate::directory::get_codegraph_dir(project_root)
        .join("swift")
        .join("module-cache");
    let mut first_error = None;
    for command in swift_commands(file) {
        match emit_ir(file, &command, &cache, deadline) {
            Ok(ir) => return Ok(Arc::from(ir)),
            Err(error @ LlvmError::Tool(_)) => return Err(error),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    Err(first_error.unwrap_or_else(|| LlvmError::Tool("no way to compile the file".to_string())))
}

/// The ways to compile `file` (absolute, symlinks resolved), best first: its module in the
/// nearest SwiftPM manifest that lists it; else, in a package, its target directory; else the
/// Swift files of its directory, then the file alone.
pub fn swift_commands(file: &Path) -> Vec<SwiftCommand> {
    for directory in file.ancestors().skip(1) {
        for config in ["debug", "release"] {
            let manifest = directory.join(".build").join(format!("{config}.yaml"));
            if !manifest.is_file() {
                continue;
            }
            if let Some(found) = manifest_commands(&manifest)
                .iter()
                .find(|command| source_spelling(command, file).is_some())
            {
                return vec![found.clone()];
            }
        }
        if directory.join("Package.swift").is_file() {
            if let Some(guess) = package_command(directory, file) {
                return vec![guess];
            }
            break;
        }
    }
    loose_commands(file)
}

/// How `command` spells `file` among its sources.
fn source_spelling<'c>(command: &'c SwiftCommand, file: &Path) -> Option<&'c String> {
    command
        .sources
        .iter()
        .find(|source| resolve(&command.directory, source) == file)
}

/// Flags followed by a value that only name outputs, link inputs or the build's caches.
const DROP_WITH_VALUE: &[&str] = &[
    "-o",
    "-output-file-map",
    "-supplementary-output-file-map",
    "-emit-module-path",
    "-emit-module-doc-path",
    "-emit-module-source-info-path",
    "-emit-module-interface-path",
    "-emit-private-module-interface-path",
    "-emit-package-module-interface-path",
    "-emit-objc-header-path",
    "-emit-dependencies-path",
    "-emit-reference-dependencies-path",
    "-emit-abi-descriptor-path",
    "-emit-api-descriptor-path",
    "-emit-tbd-path",
    "-emit-const-values-path",
    "-emit-loaded-module-trace-path",
    "-emit-symbol-graph-dir",
    "-symbol-graph-minimum-access-level",
    "-index-store-path",
    "-index-unit-output-path",
    "-serialize-diagnostics-path",
    "-module-cache-path",
    "-pch-output-dir",
    "-j",
    "-num-threads",
    "-Xlinker",
    "-Xclang-linker",
    "-L",
    "-l",
    "-framework",
    "-tools-directory",
];

/// Driver flags that make outputs, warnings, optimization or debug info, or schedule jobs: none
/// changes the source's control flow, and `-Onone -g` must stay in charge.
static DROP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(-c|-g\S*|-O\S*|-j\d+|-v|-wmo|-whole-module-optimization|-no-whole-module-optimization|-incremental|-enable-batch-mode|-disable-batch-mode|-emit-module|-emit-module-interface|-emit-library|-emit-executable|-emit-object|-emit-dependencies|-emit-objc-header|-emit-tbd|-emit-symbol-graph|-serialize-diagnostics|-parseable-output|-use-frontend-parseable-output|-color-diagnostics|-no-color-diagnostics|-save-temps|-static|-static-stdlib|-static-executable|-no-static-stdlib|-warnings-as-errors|-no-warnings-as-errors|-suppress-warnings|-explicit-module-build|-experimental-emit-module-separately|-emit-module-separately|-no-emit-module-separately|-enable-incremental-file-hashing|-continue-building-after-errors|-debug-info-format=\S*|-dwarf-version=\S*|-driver-\S+)$",
    )
    .expect("valid regex")
});

/// A driver argv (`swiftc …`) as frontend flags, and its `-working-directory`: sources (`.swift`
/// words, `@file` lists) are left out, `-Xfrontend` values passed straight, `-Xcc` pairs kept.
fn frontend_args(argv: &[String]) -> (Vec<String>, Option<PathBuf>) {
    let mut args = Vec::new();
    let mut directory = None;
    let mut words = argv.iter().skip(1);
    while let Some(arg) = words.next() {
        match arg.as_str() {
            "-working-directory" => directory = words.next().map(PathBuf::from),
            "-Xfrontend" => args.extend(words.next().cloned()),
            "-Xcc" | "-Xllvm" => {
                if let Some(value) = words.next() {
                    args.extend([arg.clone(), value.clone()]);
                }
            }
            word if DROP_WITH_VALUE.contains(&word) => {
                words.next();
            }
            word if DROP.is_match(word) || word.starts_with('@') || word.ends_with(".swift") => {}
            _ => args.push(arg.clone()),
        }
    }
    (args, directory)
}

type Manifest = Arc<Vec<SwiftCommand>>;

/// The Swift module compiles of a SwiftPM manifest, read again when it changes.
fn manifest_commands(path: &Path) -> Manifest {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, (Option<SystemTime>, Manifest)>>> =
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
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let package = path
        .parent()
        .and_then(Path::parent)
        .unwrap_or(Path::new("/"));
    let commands = Arc::new(read_manifest(&text, package));
    cache.insert(path.to_path_buf(), (modified, Arc::clone(&commands)));
    commands
}

/// The manifest's commands that compile a Swift module: an entry whose `args` run `swiftc`
/// with a `-module-name` over `.swift` inputs (a link step's inputs are objects). The manifest
/// is YAML whose `inputs` and `args` are JSON arrays on one line each.
fn read_manifest(text: &str, package: &Path) -> Vec<SwiftCommand> {
    let mut commands = Vec::new();
    let mut inputs: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.starts_with("  \"") {
            inputs.clear();
        } else if let Some(list) = line.strip_prefix("    inputs: ") {
            inputs = serde_json::from_str(list).unwrap_or_default();
        } else if let Some(list) = line.strip_prefix("    args: ") {
            let argv: Vec<String> = serde_json::from_str(list).unwrap_or_default();
            let swiftc = argv.first().is_some_and(|program| {
                Path::new(program)
                    .file_name()
                    .is_some_and(|name| name == "swiftc")
            });
            let sources: Vec<String> = inputs
                .drain(..)
                .filter(|input| input.ends_with(".swift"))
                .collect();
            if !swiftc || sources.is_empty() || !argv.iter().any(|arg| arg == "-module-name") {
                continue;
            }
            let (args, directory) = frontend_args(&argv);
            commands.push(SwiftCommand {
                directory: directory.unwrap_or_else(|| package.to_path_buf()),
                sources,
                args,
                origin: Origin::Manifest,
            });
        }
    }
    commands
}

/// SwiftPM's default target roots.
const TARGET_ROOTS: &[&str] = &["Sources", "Source", "src", "srcs", "Tests", "Plugins"];

static TOOLS_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"swift-tools-version:\s*(\d+)").expect("valid regex"));

/// The module of `file` in the package at `package` when it lies in a target directory
/// (`Sources/<Target>/…`): every Swift file there, flags as SwiftPM sets them for a debug
/// build, the package's built modules (`.build/debug`) importable.
fn package_command(package: &Path, file: &Path) -> Option<SwiftCommand> {
    let relative = file.strip_prefix(package).ok()?;
    let mut parts = relative.components();
    let root = parts.next()?.as_os_str().to_str()?;
    let target = parts.next()?.as_os_str().to_str()?;
    parts.next()?;
    if !TARGET_ROOTS.contains(&root) {
        return None;
    }
    let sources = swift_files(&package.join(root).join(target), true);
    let manifest = std::fs::read_to_string(package.join("Package.swift")).unwrap_or_default();
    let tools_major: u32 = TOOLS_VERSION
        .captures(manifest.lines().next().unwrap_or_default())
        .and_then(|caps| caps[1].parse().ok())
        .unwrap_or(5);
    let identity = package
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut args = vec![
        "-module-name".to_string(),
        c99_name(target),
        "-package-name".to_string(),
        c99_name(&identity),
        "-swift-version".to_string(),
        if tools_major >= 6 { "6" } else { "5" }.to_string(),
        "-DSWIFT_PACKAGE".to_string(),
        "-DDEBUG".to_string(),
    ];
    if !has_main(&sources) {
        args.push("-parse-as-library".to_string());
    }
    for modules in [".build/debug/Modules", ".build/debug"] {
        let directory = package.join(modules);
        if directory.is_dir() {
            args.extend(["-I".to_string(), directory.display().to_string()]);
        }
    }
    Some(SwiftCommand {
        directory: package.to_path_buf(),
        sources,
        args,
        origin: Origin::Package,
    })
}

/// A file outside any package: with the other Swift files of its directory as one module, then
/// alone (a directory of scripts is no module). Like the driver, a lone file is a script unless
/// it has an `@main` type, and several files are a library unless one is `main.swift`.
fn loose_commands(file: &Path) -> Vec<SwiftCommand> {
    let directory = file.parent().unwrap_or(Path::new("/")).to_path_buf();
    let module = |sources: Vec<String>| {
        let library = if let [only] = sources.as_slice() {
            std::fs::read_to_string(directory.join(only)).is_ok_and(|text| text.contains("@main"))
        } else {
            !has_main(&sources)
        };
        let mut args = vec!["-module-name".to_string(), "main".to_string()];
        if library {
            args.push("-parse-as-library".to_string());
        }
        SwiftCommand {
            directory: directory.clone(),
            sources,
            args,
            origin: Origin::Loose,
        }
    };
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let siblings: Vec<String> = swift_files(&directory, false)
        .into_iter()
        .filter_map(|path| {
            Path::new(&path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect();
    let mut commands = Vec::new();
    if siblings.len() > 1 {
        commands.push(module(siblings));
    }
    commands.push(module(vec![name]));
    commands
}

fn has_main(sources: &[String]) -> bool {
    sources.iter().any(|source| {
        Path::new(source)
            .file_name()
            .is_some_and(|name| name == "main.swift")
    })
}

/// The `.swift` files under `directory` (absolute, in path order), its subdirectories too when
/// `recursive`; hidden directories and symlinks are skipped.
fn swift_files(directory: &Path, recursive: bool) -> Vec<String> {
    let mut found = Vec::new();
    let mut todo = vec![directory.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            if kind.is_dir() && recursive && !hidden {
                todo.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "swift") {
                found.push(path.display().to_string());
            }
        }
    }
    found.sort();
    found
}

/// A target or package name as a Swift module name: what is no identifier character becomes `_`.
fn c99_name(name: &str) -> String {
    let mut module: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if module.starts_with(|c: char| c.is_ascii_digit()) {
        module.insert(0, '_');
    }
    module
}

/// The macro plugin flags the driver passes the frontend (which finds no plugins by itself):
/// the toolchain's in-process plugin server and its `host/plugins` directories, located from
/// `swiftc -print-target-info`'s resource directory. Read once per process.
fn plugin_args() -> &'static [String] {
    static ARGS: LazyLock<Vec<String>> = LazyLock::new(|| {
        let mut info = Command::new("swiftc");
        info.arg("-print-target-info");
        let Ok(run) = run_captured(&mut info, None, Duration::from_secs(60)) else {
            return Vec::new();
        };
        let resource = serde_json::from_str::<serde_json::Value>(&run.stdout)
            .ok()
            .and_then(|info| {
                info["paths"]["runtimeResourcePath"]
                    .as_str()
                    .map(PathBuf::from)
            });
        let Some(resource) = resource else {
            return Vec::new();
        };
        let host = resource.join("host");
        let local = resource.join("../../local/lib/swift/host/plugins");
        let mut args = Vec::new();
        for server in [
            "libSwiftInProcPluginServer.so",
            "libSwiftInProcPluginServer.dylib",
        ] {
            if host.join(server).is_file() {
                args.push("-in-process-plugin-server-path".to_string());
                args.push(host.join(server).display().to_string());
            }
        }
        for plugins in [host.join("plugins"), local] {
            if plugins.is_dir() {
                args.extend(["-plugin-path".to_string(), plugins.display().to_string()]);
            }
        }
        args
    });
    &ARGS
}

/// Modules only Apple's SDKs ship: a swiftc without one (Linux) can never import them.
const APPLE_SDK_MODULES: &[&str] = &[
    "AppKit",
    "AppIntents",
    "ActivityKit",
    "AVFoundation",
    "AVKit",
    "Combine",
    "CoreGraphics",
    "CoreHaptics",
    "CoreLocation",
    "CoreML",
    "CoreMotion",
    "EventKit",
    "MapKit",
    "Network",
    "Observation",
    "os",
    "Photos",
    "QuartzCore",
    "Security",
    "Speech",
    "StoreKit",
    "SwiftData",
    "SwiftUI",
    "UIKit",
    "UserNotifications",
    "WidgetKit",
];

/// Whether a compile error is `no such module` for an Apple SDK module.
fn apple_sdk_module(error: &str) -> bool {
    error
        .split_once("no such module '")
        .and_then(|(_, rest)| rest.split_once('\''))
        .is_some_and(|(module, _)| APPLE_SDK_MODULES.contains(&module))
}

/// The textual IR of `file` compiled as the primary file of `command`'s module at `-Onone` with
/// debug info. A frontend without `-emit-irgen` gets `-emit-ir`.
fn emit_ir(
    file: &Path,
    command: &SwiftCommand,
    cache: &Path,
    deadline: Option<Instant>,
) -> Result<String, LlvmError> {
    let primary = source_spelling(command, file)
        .cloned()
        .unwrap_or_else(|| file.display().to_string());
    let budget = within(SWIFTC_BUDGET, deadline);
    let run = |mode: &str| {
        let mut swiftc = Command::new("swiftc");
        swiftc
            .args(["-frontend", mode, "-primary-file", &primary])
            .args(command.sources.iter().filter(|source| **source != primary))
            .args(&command.args)
            .args(plugin_args())
            .args(["-Onone", "-g", "-suppress-warnings", "-module-cache-path"])
            .arg(cache)
            .args(["-o", "-"])
            .current_dir(&command.directory);
        run_captured(&mut swiftc, None, budget)
            .map_err(|error| LlvmError::Tool(format!("cannot run swiftc: {error}")))
    };
    let mut result = run("-emit-irgen")?;
    if result.success == Some(false) && result.stderr.contains("-emit-irgen") {
        result = run("-emit-ir")?;
    }
    match result.success {
        Some(true) => Ok(result.stdout),
        None => Err(LlvmError::Tool(format!(
            "swiftc ran out of time ({} s) compiling the file to LLVM IR",
            budget.as_secs()
        ))),
        Some(false) => {
            let first = result
                .stderr
                .lines()
                .find(|line| line.contains("error:"))
                .map(str::trim)
                .map(str::to_string)
                .unwrap_or_else(|| result.stderr.trim().chars().take(200).collect());
            let hint = match command.origin {
                _ if apple_sdk_module(&first) => {
                    " (an Apple SDK module: this toolchain has no Apple SDK, so the file never compiles here)"
                }
                Origin::Manifest => "",
                Origin::Package => {
                    " (build the package with `swift build --build-system native` so codegraph reads its real flags and its imports resolve)"
                }
                Origin::Loose => " (not in a Swift package)",
            };
            Err(LlvmError::Compile(format!(
                "swiftc could not compile the file to LLVM IR: {first}{hint}"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn driver_flags_become_frontend_flags_without_outputs_or_sources() {
        let argv = words(
            "/usr/bin/swiftc -module-name AP -emit-dependencies -emit-module -emit-module-path /b/AP.swiftmodule \
             -output-file-map /b/ofm.json -parse-as-library -incremental -c @/b/sources -I /b/Modules \
             -target x86_64-unknown-linux-gnu -enable-batch-mode -index-store-path /b/index -Onone \
             -enable-testing -Xfrontend -enable-cross-import-overlays -j24 -DSWIFT_PACKAGE \
             -module-cache-path /b/MC -parseable-output -swift-version 6 -g -Xcc -fPIC -Xcc -g \
             -package-name ap a.swift",
        );
        let (args, directory) = frontend_args(&argv);
        assert_eq!(
            args,
            words(
                "-module-name AP -parse-as-library -I /b/Modules -target x86_64-unknown-linux-gnu \
                 -enable-testing -enable-cross-import-overlays -DSWIFT_PACKAGE -swift-version 6 \
                 -Xcc -fPIC -Xcc -g -package-name ap"
            )
        );
        assert_eq!(directory, None);
    }

    #[test]
    fn a_manifest_yields_its_swift_module_compiles_only() {
        let text = r#"client:
  name: basic
commands:
  "C.Lib-debug.module":
    tool: shell
    inputs: ["/p/Sources/Lib/A.swift","/p/Sources/Lib/B c.swift","/p/.build/debug/swift-version.txt"]
    outputs: ["/p/.build/debug/Lib.build/A.swift.o"]
    description: "Compiling Swift Module 'Lib' (2 sources)"
    args: ["/tc/bin/swiftc","-module-name","Lib","-c","@/p/.build/debug/Lib.build/sources","-DDEBUG"]

  "C.app-debug.exe":
    tool: shell
    inputs: ["/p/.build/debug/Lib.build/A.swift.o"]
    args: ["/tc/bin/swiftc","-L","/p/.build/debug","-o","/p/.build/debug/app","-module-name","app","-emit-executable"]

  "C.cmod":
    tool: clang
    inputs: ["/p/Sources/C/x.c"]
    args: ["/usr/bin/clang","-c","/p/Sources/C/x.c"]
"#;
        let commands = read_manifest(text, Path::new("/p"));
        assert_eq!(
            commands,
            [SwiftCommand {
                directory: PathBuf::from("/p"),
                sources: vec![
                    "/p/Sources/Lib/A.swift".to_string(),
                    "/p/Sources/Lib/B c.swift".to_string()
                ],
                args: words("-module-name Lib -DDEBUG"),
                origin: Origin::Manifest,
            }]
        );
    }

    #[test]
    fn an_unbuilt_package_target_is_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("my-pkg");
        let target = root.join("Sources/My-Lib");
        std::fs::create_dir_all(target.join("Sub")).unwrap();
        std::fs::write(root.join("Package.swift"), "// swift-tools-version: 6.0\n").unwrap();
        for file in ["A.swift", "Sub/B.swift"] {
            std::fs::write(target.join(file), "func f() {}\n").unwrap();
        }
        let commands = swift_commands(&target.join("Sub/B.swift"));
        let [command] = commands.as_slice() else {
            panic!("{commands:?}");
        };
        assert_eq!(command.origin, Origin::Package);
        assert_eq!(
            command.sources,
            [
                target.join("A.swift").display().to_string(),
                target.join("Sub/B.swift").display().to_string()
            ]
        );
        assert_eq!(
            command.args,
            words(
                "-module-name My_Lib -package-name my_pkg -swift-version 6 -DSWIFT_PACKAGE \
                 -DDEBUG -parse-as-library"
            )
        );
    }

    #[test]
    fn a_loose_file_tries_its_directory_then_itself() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(
            root.join("a.swift"),
            "@main struct App { static func main() {} }\n",
        )
        .unwrap();
        std::fs::write(root.join("b.swift"), "func g() {}\n").unwrap();
        let commands = swift_commands(&root.join("a.swift"));
        let shapes: Vec<(usize, bool)> = commands
            .iter()
            .map(|command| {
                (
                    command.sources.len(),
                    command.args.contains(&"-parse-as-library".to_string()),
                )
            })
            .collect();
        assert_eq!(shapes, [(2, true), (1, true)]);
        assert!(
            commands
                .iter()
                .all(|command| command.origin == Origin::Loose)
        );
    }
}
