# MCP server, daemon and proxy

How `codegraph serve --mcp` serves a session (`src/mcp/`). Binding rules:
CLAUDE.md "MCP server".

- **rmcp is the only MCP implementation.** Direct stdio, daemon connections and the direct fallback all serve one per-connection
  `CodeGraphService` (`src/mcp/service.rs`). The Unix proxy (`src/mcp/proxy.rs`) checks the daemon hello/version, then
  forwards bytes and runs the PPID watchdog. Protocol behaviour belongs in the service, never in the proxy.
- **Mode selection** (`src/mcp/server.rs::MCPServer::start`): `CODEGRAPH_DAEMON_INTERNAL` → daemon; `CODEGRAPH_NO_DAEMON` →
  direct; no `.codegraph/` owned by this checkout → direct (`resolve_daemon_root`), so a nested worktree never joins the main
  checkout's daemon; non-Unix → direct. Otherwise `server/proxy.rs::connect_or_spawn`: it probes 100 ms
  (`EXISTING_DAEMON_PROBE_MS`). If no daemon answers, it spawns a detached daemon (`setsid`, log `.codegraph/daemon.log`) and
  **this session runs direct**. A version mismatch also means direct.
- **Hello line.** The daemon writes one JSON `DaemonHello` line only *after* registering the client (`src/mcp/daemon.rs`).
  `src/mcp/proxy/connection.rs::connect_with_hello_until` requires an exact `CODEGRAPH_PACKAGE_VERSION` match.
- **`UnixStream::from_std` must run inside `runtime.block_on`**
  (`src/mcp/server/daemon.rs::EngineSessionFactory::serve_connection`). Accepts run on std threads; converting outside
  the runtime panics ("no reactor running") and leaks the client refcount.
- **Daemon lifecycle** (`src/mcp/daemon.rs`): the PID lock is an atomic `hard_link` of a fully written temp record. Attached
  clients disarm the idle timer (`CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS`, default 300 s, 0 = never) and make the daemon ignore
  SIGTERM. `finish_stop` removes the lock last, and only if the lock still holds our PID. The daemon has no PPID watchdog by
  design; the proxy has it.
- **One engine thread.** `MCPEngine` holds `Rc<CodeGraph>`. Services reach it through `src/mcp/engine/handle.rs::EngineHandle`.
  rmcp cancellation is bridged to the engine's `AtomicBool` (`service/execution.rs`). A cancelled call is not recorded in the
  session ledger.
- **Project resolution** (`src/mcp/service.rs::ensure_project`): `--path`, then the first `roots/list` entry (5 s timeout),
  then cwd. `roots/list_changed` bumps `roots_epoch`. `service/root.rs::file_uri_to_path` strictly percent-decodes `file://`.
- **`tools/list` can change mid-session.** After each call, `refresh_tools` diffs the tool list and sends
  `notify_tool_list_changed` (`service/execution.rs`). A tool definition that depends on the project must serialize the same
  when nothing has changed.
