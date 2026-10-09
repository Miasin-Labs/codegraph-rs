//! Standalone MCP stdio server binary.
//!
//! Starts the same `MCPServer` as `codegraph serve --mcp`. The integration
//! suite (`tests/mcp_server_test.rs`) spawns this via
//! `env!("CARGO_BIN_EXE_codegraph-mcp-server")`.
//!
//! Accepted args (the `serve` / `--mcp` tokens are accepted and ignored so
//! the daemon re-spawn invocation `<exe> serve --mcp --path <root>` works
//! against this binary too):
//!   --path/-p <path>   project path, resolved against the cwd
//!   --no-watch         disable the file watcher → CODEGRAPH_NO_WATCH=1

use codegraph::mcp::MCPServer;

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let mut project_path: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "serve" | "--mcp" => {}
            // Route --no-watch through the env var the watcher and MCP
            // server honor.
            "--no-watch" => std::env::set_var("CODEGRAPH_NO_WATCH", "1"),
            "--path" | "-p" => project_path = args.next(),
            _ => {}
        }
    }

    let resolved = project_path.map(|p| {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/"));
        codegraph::utils::lexical_resolve(&cwd, &p)
            .to_string_lossy()
            .to_string()
    });

    let server = MCPServer::new(resolved);
    if let Err(err) = server.start().await {
        eprintln!("Failed to start server: {err}");
        std::process::exit(1);
    }
}
