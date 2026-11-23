//! CodeGraph Utilities

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Current wall-clock time in epoch milliseconds; 0 if the clock reads before the epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Run `command` until it exits or `budget` passes; then its whole process
/// group is killed and `Ok(None)` returned. The command is started in a
/// process group of its own (unix), so the kill reaches what it spawned.
pub(crate) fn run_bounded(
    command: &mut std::process::Command,
    budget: std::time::Duration,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if started.elapsed() >= budget {
            kill_process_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// SIGKILL the process group `pid` leads.
#[cfg(unix)]
pub(crate) fn kill_process_group(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(not(unix))]
pub(crate) fn kill_process_group(_pid: u32) {}

/// Check whether a process is alive.
///
/// On Linux additionally treats zombie processes as dead, since `kill(pid, 0)`
/// succeeds for zombies (matters for lock-holder liveness checks in containers).
#[cfg(unix)]
pub fn is_process_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // POSIX gives pid 0 and negative values process-group/all-process
    // semantics. Never let an untrusted lockfile reach those forms.
    if pid <= 1 {
        return false;
    }
    let alive = unsafe { libc::kill(pid, 0) };
    if alive != 0 {
        // EPERM means the process exists but we can't signal it
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat"))
            && let Some(close) = stat.rfind(')')
        {
            let state = stat[close + 1..].trim_start().chars().next();
            if state == Some('Z') {
                return false;
            }
        }
    }
    true
}

#[cfg(windows)]
pub fn is_process_alive(pid: u32) -> bool {
    // Conservative check via OpenProcess would need windows-sys; use tasklist-free
    // approach: kill with signal 0 has no direct equivalent. Treat as alive only
    // if the process can be opened.
    use std::process::Command;
    Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
        .unwrap_or(false)
}

// ============================================================
// SECURITY UTILITIES
// ============================================================

/// Sensitive system directories that should never be used as project roots.
/// Checked on all platforms; non-applicable paths are harmlessly skipped.
pub const SENSITIVE_PATHS: [&str; 18] = [
    "/",
    "/etc",
    "/usr",
    "/bin",
    "/sbin",
    "/var",
    "/tmp",
    "/dev",
    "/proc",
    "/sys",
    "/root",
    "/boot",
    "/lib",
    "/lib64",
    "/opt",
    "c:\\",
    "c:\\windows",
    "c:\\windows\\system32",
];

/// Join `rel` onto `base` (an absolute `rel` replaces it) and normalize
/// `.`/`..` components lexically (without hitting the filesystem).
pub fn lexical_resolve(base: &Path, rel: &str) -> PathBuf {
    let joined = if Path::new(rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        base.join(rel)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        use std::path::Component::*;
        match comp {
            CurDir => {}
            ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// Validate that a resolved file path stays within the project root.
/// Prevents path traversal attacks (e.g. node.filePath = "../../etc/passwd").
///
/// Returns the resolved absolute path, or `None` if it escapes the root.
pub fn validate_path_within_root(project_root: &Path, file_path: &str) -> Option<PathBuf> {
    let normalized_root = lexical_resolve(Path::new(""), &project_root.to_string_lossy());
    let resolved = lexical_resolve(&normalized_root, file_path);

    if resolved == normalized_root || resolved.starts_with(&normalized_root) {
        Some(resolved)
    } else {
        None
    }
}

/// Process-wide cache of canonicalized project roots, keyed by the root path
/// as given. Caching is sound because a project root's real path is stable for
/// the lifetime of the process; if a root directory is replaced mid-run, the
/// worst case for newly cached entries equals today's uncached behavior.
/// Canonicalization failures are NOT cached, so transient errors are retried.
static REAL_ROOT_CACHE: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();

/// Canonicalize `project_root`, memoizing the result in [`REAL_ROOT_CACHE`].
///
/// Returns `None` (without caching) when canonicalization fails.
pub(crate) fn canonicalized_root_cached(project_root: &Path) -> Option<PathBuf> {
    let cache = REAL_ROOT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(map) = cache.lock()
        && let Some(real_root) = map.get(project_root)
    {
        return Some(real_root.clone());
    }
    // Miss: canonicalize outside the lock (syscall), then insert.
    let real_root = fs::canonicalize(project_root).ok()?;
    if let Ok(mut map) = cache.lock() {
        map.insert(project_root.to_path_buf(), real_root.clone());
    }
    Some(real_root)
}

/// Resolve an existing filesystem path to its canonical target and require
/// that target to remain within the canonical project root.
///
/// Callers that are about to read a file should open the returned canonical
/// path rather than re-opening the lexical path, which could otherwise follow
/// a symlink replacement outside the project after validation.
pub fn resolve_existing_path_within_root_real(
    project_root: &Path,
    file_path: &str,
) -> Option<PathBuf> {
    let resolved = validate_path_within_root(project_root, file_path)?;
    let real_path = fs::canonicalize(&resolved).ok()?;
    let real_root = canonicalized_root_cached(project_root)?;

    if real_path == real_root || real_path.starts_with(&real_root) {
        Some(real_path)
    } else {
        None
    }
}

/// Validate an existing filesystem path using both lexical and realpath checks.
///
/// This preserves the lexical path for callers that need project-relative path
/// identity. Callers that read the target should prefer
/// [`resolve_existing_path_within_root_real`] and open the returned canonical
/// path directly.
pub fn validate_existing_path_within_root_real(
    project_root: &Path,
    file_path: &str,
) -> Option<PathBuf> {
    let resolved = validate_path_within_root(project_root, file_path)?;
    resolve_existing_path_within_root_real(project_root, file_path)?;
    Some(resolved)
}

/// Validate that a path is a safe project root directory.
///
/// Rejects sensitive system directories and ensures the path is a real,
/// existing directory, to prevent arbitrary directory access.
///
/// Returns an error message if invalid, or `None` if valid.
pub fn validate_project_path(dir_path: &Path) -> Option<String> {
    let resolved = lexical_resolve(
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
        &dir_path.to_string_lossy(),
    );
    let resolved_str = resolved.to_string_lossy().to_string();
    let lower = resolved_str.to_lowercase();

    // Block sensitive system directories
    if SENSITIVE_PATHS.contains(&resolved_str.as_str()) || SENSITIVE_PATHS.contains(&lower.as_str())
    {
        return Some(format!(
            "Refusing to operate on sensitive system directory: {resolved_str}"
        ));
    }

    // Also block the home directory, its ancestors, and sensitive children.
    if let Some(home) = dirs::home_dir() {
        let home = lexical_resolve(&PathBuf::from("/"), &home.to_string_lossy());
        if resolved == home {
            return Some(format!(
                "Refusing to operate on your home directory: {resolved_str}"
            ));
        }
        if home.starts_with(&resolved) {
            return Some(format!(
                "Refusing to operate on a parent of your home directory: {resolved_str}"
            ));
        }
        for dir in [".ssh", ".gnupg", ".aws", ".config"] {
            let sensitive = home.join(dir);
            if resolved == sensitive || resolved.starts_with(&sensitive) {
                return Some(format!(
                    "Refusing to operate on sensitive directory: {resolved_str}"
                ));
            }
        }
    }

    // Verify it's a real directory
    match fs::metadata(&resolved) {
        Ok(meta) if meta.is_dir() => None,
        Ok(_) => Some(format!("Path is not a directory: {resolved_str}")),
        Err(_) => Some(format!(
            "Path does not exist or is not accessible: {resolved_str}"
        )),
    }
}

/// Check if a file path resolves to a location within the given root directory.
pub fn is_path_within_root(file_path: &str, root_dir: &Path) -> bool {
    let resolved_root = lexical_resolve(
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
        &root_dir.to_string_lossy(),
    );
    let resolved_path = lexical_resolve(&resolved_root, file_path);
    resolved_path == resolved_root || resolved_path.starts_with(&resolved_root)
}

/// Safely parse JSON with a fallback value.
/// Prevents crashes from corrupted database metadata.
pub fn safe_json_parse<T: serde::de::DeserializeOwned>(value: &str, fallback: T) -> T {
    serde_json::from_str(value).unwrap_or(fallback)
}

/// Normalize a file path to use forward slashes.
/// Fixes Windows backslash paths so glob matching works consistently.
pub fn normalize_path(file_path: &str) -> String {
    file_path.replace('\\', "/")
}

/// `s` with its first character uppercased: the type name a receiver such as
/// `recorder` may stand for (`Recorder`).
pub fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

pub fn sha256_hex(content: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(content);
    let out = hasher.finalize();
    let mut s = String::with_capacity(64);
    for b in out {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

// ============================================================
// FILE LOCK
// ============================================================

/// Cross-process file lock using a lock file with PID tracking.
///
/// Prevents multiple processes (e.g. `index`, `sync`, `mir sync`) from
/// writing to the same database simultaneously.
/// While held, a heartbeat thread refreshes the lock file's modification time,
/// so a write that outlasts [`Self::STALE_TIMEOUT_MS`] (a full rebuild of a
/// large project) is never taken for a stale lock by another process.
pub struct FileLock {
    lock_path: PathBuf,
    held: bool,
    heartbeat: Option<Heartbeat>,
}

/// The thread that refreshes a held lock file's modification time; dropping
/// the sender stops it.
struct Heartbeat {
    stop: std::sync::mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl Heartbeat {
    fn start(lock_path: PathBuf, every: std::time::Duration) -> Option<Self> {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let pid = std::process::id();
        let thread = std::thread::Builder::new()
            .name("codegraph-lock-heartbeat".into())
            .spawn(move || {
                while stopped.recv_timeout(every) == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    // Refresh only a lock this process still owns.
                    let ours = fs::read_to_string(&lock_path)
                        .is_ok_and(|content| content.trim().parse::<u32>() == Ok(pid));
                    if !ours {
                        return;
                    }
                    if let Ok(file) = fs::OpenOptions::new().write(true).open(&lock_path) {
                        let _ = file.set_modified(SystemTime::now());
                    }
                }
            })
            .ok()?;
        Some(Heartbeat { stop, thread })
    }

    fn stop(self) {
        drop(self.stop);
        let _ = self.thread.join();
    }
}

impl FileLock {
    /// Locks older than this are considered stale regardless of PID status.
    const STALE_TIMEOUT_MS: u128 = 2 * 60 * 1000; // 2 minutes

    /// How often a held lock refreshes its file: well inside the stale timeout.
    const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(20);

    pub fn new(lock_path: impl Into<PathBuf>) -> Self {
        FileLock {
            lock_path: lock_path.into(),
            held: false,
            heartbeat: None,
        }
    }

    /// Whether this handle holds the lock.
    pub fn is_held(&self) -> bool {
        self.held
    }

    /// [`Self::acquire`], waiting up to `wait` for another process to release
    /// the lock.
    pub fn acquire_within(&mut self, wait: std::time::Duration) -> crate::error::Result<()> {
        let deadline = std::time::Instant::now().checked_add(wait);
        loop {
            match self.acquire() {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let now = std::time::Instant::now();
                    if deadline.is_some_and(|deadline| now >= deadline) {
                        return Err(error);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
    }

    /// PID of the live process holding this lock, if any. A lock file that is
    /// unreadable, older than the stale timeout, or owned by a dead process is
    /// not held.
    pub fn live_holder(&self) -> Option<u32> {
        let content = fs::read_to_string(&self.lock_path).ok()?;
        let pid: u32 = content.trim().parse().ok()?;
        let age = fs::metadata(&self.lock_path)
            .ok()?
            .modified()
            .ok()?
            .elapsed()
            .ok()?
            .as_millis();
        // Treat locks older than the timeout as stale, regardless of PID
        (age < Self::STALE_TIMEOUT_MS && is_process_alive(pid)).then_some(pid)
    }

    /// Acquire the lock. Errors if the lock is held by another live process.
    pub fn acquire(&mut self) -> crate::error::Result<()> {
        use crate::error::CodeGraphError;

        if let Some(pid) = self.live_holder() {
            return Err(CodeGraphError::other(format!(
                "CodeGraph database is locked by another process (PID {pid}). \
                 If this is stale, delete {}",
                self.lock_path.display()
            )));
        }
        // Stale lock (dead process or timed out) or unreadable - remove it
        if self.lock_path.exists() {
            let _ = fs::remove_file(&self.lock_path);
        }

        // Write our PID to the lock file using exclusive create
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.lock_path)
        {
            Ok(mut f) => {
                use std::io::Write;
                let _ = write!(f, "{}", std::process::id());
                self.held = true;
                self.heartbeat = Heartbeat::start(self.lock_path.clone(), Self::HEARTBEAT);
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Race condition: another process grabbed the lock between check and write
                Err(CodeGraphError::other(format!(
                    "CodeGraph database is locked by another process. \
                     If this is stale, delete {}",
                    self.lock_path.display()
                )))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Release the lock.
    pub fn release(&mut self) {
        if !self.held {
            return;
        }
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.stop();
        }
        // Only remove if we still own it (check PID)
        if let Ok(content) = fs::read_to_string(&self.lock_path)
            && content.trim().parse::<u32>() == Ok(std::process::id())
        {
            let _ = fs::remove_file(&self.lock_path);
        }
        self.held = false;
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A held lock's heartbeat keeps its file fresh, so a write that outlasts
    /// the stale timeout is not taken over; it stops once the lock is gone.
    #[test]
    fn the_heartbeat_refreshes_a_held_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("codegraph.lock");
        fs::write(&path, std::process::id().to_string()).unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(600);
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let heartbeat =
            Heartbeat::start(path.clone(), std::time::Duration::from_millis(20)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        heartbeat.stop();
        let age = fs::metadata(&path)
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap();
        assert!(age < std::time::Duration::from_secs(60), "{age:?}");
        assert_eq!(FileLock::new(&path).live_holder(), Some(std::process::id()));
    }

    /// `acquire_within` waits for another holder's release; `acquire` does not.
    #[test]
    fn acquire_within_waits_for_the_release() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("codegraph.lock");
        fs::write(&path, std::process::id().to_string()).unwrap();
        let mut lock = FileLock::new(&path);
        assert!(lock.acquire().is_err());
        assert!(
            lock.acquire_within(std::time::Duration::from_millis(100))
                .is_err()
        );
        let release = {
            let path = path.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(200));
                fs::remove_file(&path).unwrap();
            })
        };
        lock.acquire_within(std::time::Duration::from_secs(10))
            .unwrap();
        release.join().unwrap();
        assert!(lock.is_held());
        lock.release();
        assert!(!path.exists());
    }

    #[test]
    fn current_process_is_alive() {
        assert!(is_process_alive(std::process::id()));
    }

    #[test]
    fn validate_path_within_root_blocks_traversal() {
        let root = Path::new("/home/user/project");
        assert!(validate_path_within_root(root, "src/main.rs").is_some());
        assert!(validate_path_within_root(root, "../../etc/passwd").is_none());
        assert!(validate_path_within_root(root, "a/../../../etc/passwd").is_none());
        // The root itself is allowed
        assert_eq!(
            validate_path_within_root(root, "."),
            Some(PathBuf::from("/home/user/project"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn validate_project_path_blocks_sensitive_dirs() {
        assert!(validate_project_path(Path::new("/etc")).is_some());
        assert!(validate_project_path(Path::new("/")).is_some());
    }

    #[test]
    fn normalize_path_converts_backslashes() {
        assert_eq!(normalize_path("a\\b\\c.ts"), "a/b/c.ts");
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        // echo -n "" | sha256sum
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn file_lock_acquire_release_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("test.lock");
        let mut lock = FileLock::new(&lock_path);
        lock.acquire().unwrap();
        assert!(lock_path.exists());

        // Second lock on same path must fail while held
        let mut lock2 = FileLock::new(&lock_path);
        assert!(lock2.acquire().is_err());

        lock.release();
        assert!(!lock_path.exists());

        // Now it can be acquired again
        let mut lock3 = FileLock::new(&lock_path);
        lock3.acquire().unwrap();
        lock3.release();
    }

    #[test]
    fn safe_json_parse_falls_back() {
        let v: Vec<String> = safe_json_parse("not json", vec![]);
        assert!(v.is_empty());
        let v: Vec<String> = safe_json_parse("[\"a\"]", vec![]);
        assert_eq!(v, vec!["a"]);
    }
}
