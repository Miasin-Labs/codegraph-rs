//! CodeGraph installer (port of `src/installer/`).
//!
//! Multi-target: writes MCP server config + permissions for the agents
//! the user picks.

pub mod install;
pub mod instructions_template;
pub mod targets;

pub use install::{
    RunInstallerOptions,
    RunUninstallerOptions,
    UninstallReport,
    UninstallStatus,
    offer_watch_fallback,
    run_installer,
    run_installer_with_options,
    run_uninstaller,
    uninstall_targets,
};
