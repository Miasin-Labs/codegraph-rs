#!/bin/sh
# Old-vs-new differential of the syntax graph: codeflow's Python walkers (rcfg.py, ccfg.py)
# against codegraph::flow::syntax_flow, on every function of the given files, by name and by a
# line inside it, comparing the whole graph JSON.
#
#   tools/flow-syntax-diff/run.sh <codeflow's src/codeflow dir> FILE...
#
# FIXED=1 applies codeflow-fixes.patch to a copy of the Python first: the bugs the Rust walkers
# fix (a trailing comment taken for the returned value, C++ `throw` never seen, a C line
# answered with the first same-named function). Then every graph must be identical.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
scripts=$1
shift
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$scripts/rcfg.py" "$scripts/ccfg.py" "$work/"
if [ "${FIXED:-0}" = 1 ]; then
    patch --quiet -d "$work" -p0 < "$here/codeflow-fixes.patch"
fi
uv run --quiet --script "$here/cases.py" "$@" > "$work/cases.tsv"
cd "$here/../.."
FLOW_SYNTAX_CASES="$work/cases.tsv" CODEFLOW_SCRIPTS="$work" \
    cargo +rustc-master test --test flow_syntax_test syntax_graph_matches_codeflow_python \
    -- --ignored --nocapture
