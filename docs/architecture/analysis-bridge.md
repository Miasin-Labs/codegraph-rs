# Analysis bridge

How `src/analysis_bridge/` turns the SQLite index into the analysis crate's
`CodeGraph`, and what it leaves out.

- The bridge maps to **6** analysis kinds: Function, Struct, Enum, Module, Trait, Constant (Constant/DataSymbol/StringLiteral).
  The bridge drops Field, Property, Variable, EnumMember, TypeAlias, Parameter, Import, Export, Route, Component, Macro and
  Section (`src/analysis_bridge/mapping.rs::map_node_kind`).
- The graph is built without parsing, but `analyze complexity|cfg|dataflow`,
  `slice|taint --value-level|--source` re-read the files and re-parse them, and find each function by line/column or byte range
  (`src/analyze_ir/mod.rs::parse_source`). Rows with no stored byte range get `0..0`
  (`src/analysis_bridge/stats.rs` `nodes_missing_byte_range`). Those reports fall back to call-graph granularity and
  print a re-index note.
- Fields are not analysis nodes. Field/Property rows reach the engine only as partial-struct metadata, and only when
  `BridgeOptions::include_fields` is on (`CODEGRAPH_ANALYSIS_FIELDS=1`, `codegraph context --fields`;
  `src/analysis_bridge/builder/nodes.rs`). The snapshot cache records the flag (`src/analysis_bridge/cache.rs`), so flipping
  it forces a rebuild.
- DSL operators that have no data over the bridge: bridged nodes have revision 0, so `since N` matches nothing.
  `cfg`/`dataflow` return nothing, because IR is built on demand and never stored. `untested` returns rows only after
  `--lcov` (`builder/nodes.rs` `last_modified_revision: 0`).
