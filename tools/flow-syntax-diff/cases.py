#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["tree-sitter>=0.25", "tree-sitter-rust>=0.23", "tree-sitter-c>=0.24", "tree-sitter-cpp>=0.23"]
# ///
"""Every function with a body in the given .rs/.c/.h/.cc/.cpp/... files as two differential
cases, `FILE<TAB>NAME` and `FILE<TAB>LINE` (a line in its middle), on stdout."""

import sys
from pathlib import Path

import tree_sitter_c
import tree_sitter_cpp
import tree_sitter_rust
from tree_sitter import Language, Parser


def walk(node):
    yield node
    for child in node.children:
        yield from walk(child)


for file in sys.argv[1:]:
    path = Path(file).resolve()
    source = path.read_bytes()
    if path.suffix == ".rs":
        language, kind = tree_sitter_rust.language(), "function_item"
    elif path.suffix in (".c", ".h"):
        language, kind = tree_sitter_c.language(), "function_definition"
    else:
        language, kind = tree_sitter_cpp.language(), "function_definition"
    tree = Parser(Language(language)).parse(source)
    for fn in walk(tree.root_node):
        if fn.type != kind or fn.child_by_field_name("body") is None:
            continue
        if kind == "function_item":
            name = fn.child_by_field_name("name")
        else:
            declarator = next((n for n in walk(fn.child_by_field_name("declarator")) if n.type == "function_declarator"), None)
            name = declarator.child_by_field_name("declarator") if declarator is not None else None
        if name is not None:
            print(f"{path}\t{source[name.start_byte:name.end_byte].decode()}")
        print(f"{path}\t{(fn.start_point[0] + fn.end_point[0]) // 2 + 1}")
