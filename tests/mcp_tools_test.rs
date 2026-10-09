#[path = "mcp_tools_test/support.rs"]
mod support;

pub(crate) use support::*;

include!("mcp_tools_test/budget.rs");
include!("mcp_tools_test/explore.rs");
include!("mcp_tools_test/node.rs");
include!("mcp_tools_test/stale_slice.rs");
include!("mcp_tools_test/adaptive.rs");
include!("mcp_tools_test/blast_radius.rs");
include!("mcp_tools_test/callers_targets.rs");
include!("mcp_tools_test/blind_spots.rs");
include!("mcp_tools_test/allowlist.rs");
include!("mcp_tools_test/files_path_filter.rs");
include!("mcp_tools_test/generated.rs");
include!("mcp_tools_test/batch.rs");
include!("mcp_tools_test/insight.rs");
include!("mcp_tools_test/diagnostics.rs");
include!("mcp_tools_test/grep.rs");
include!("mcp_tools_test/recall.rs");
include!("mcp_tools_test/rules.rs");
