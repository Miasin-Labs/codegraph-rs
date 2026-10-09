#!/usr/bin/env python3
"""Precision of codegraph's call resolution against a compiler oracle (SCIP).

  precision.py run --bin <codegraph> --lang <rust|typescript|python|go> --src <dir> --name <corpus>
  precision.py report <work-dir>...

See README.md for the oracles and the verdicts.
"""

from __future__ import annotations

import argparse
import collections
import functools
import json
import math
import os
import shlex
import shutil
import sqlite3
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scip  # noqa: E402

ORACLES = {
    "rust": "rust-analyzer scip . --output {out}",
    "typescript": "scip-typescript index --output {out}",
    "python": "scip-python index . --project-name corpus --project-version 0 --output {out}",
    "go": "scip-go --output {out}",
}
SOURCE_LANGUAGES = {
    "rust": {"rust"},
    "typescript": {"typescript", "tsx", "javascript", "jsx"},
    "python": {"python"},
    "go": {"go"},
}
INDEX_ENV = {
    "CODEGRAPH_NO_DAEMON": "1",
    "CODEGRAPH_ATLAS": "0",
    "CODEGRAPH_DEPS": "0",
    "CODEGRAPH_EXTERNAL": "0",
    "CODEGRAPH_HISTORY": "0",
    "CODEGRAPH_COMPILER": "0",
    "CODEGRAPH_NO_BACKGROUND_SYNC": "1",
}
CONSTRUCTOR_NAMES = {"constructor", "__init__", "new", "New", "init", "__construct"}
CLASS_KINDS = {"class", "struct", "interface", "trait", "enum", "record"}
ABSTRACT_OWNERS = {"interface", "trait", "protocol"}
OWNER_SQL = """
select p.kind from nodes n join edges c on c.target = n.id and c.kind = 'contains' join nodes p on p.id = c.source
where n.file_path = ? and n.name = ? and ? between n.start_line and n.end_line"""
WINDOW = 24
# What may follow a callee token: arguments, a turbofish or type arguments, `?.()`, `!(`, a tagged template.
CALL_SHAPES = ("(", "::", "<", "?.", "!", "`")
RECEIVER_SHAPES = (".", "?.", "::", "->", "!")
SEPARATORS = ("::", "->", ".", "\\", "#")

EDGES_SQL = """
select e.line, e.col, coalesce(json_extract(e.metadata, '$.resolvedBy'),
         'synthesized:' || json_extract(e.metadata, '$.synthesizedBy'), '(extraction)'),
       json_extract(e.metadata, '$.confidence'), json_extract(e.metadata, '$.referenceName'),
       s.file_path, s.language, s.qualified_name, s.end_line,
       t.name, t.qualified_name, t.kind, t.file_path, t.start_line, t.end_line
from edges e join nodes s on s.id = e.source join nodes t on t.id = e.target
where e.kind = 'calls' and e.line is not null"""
UNRESOLVED_SQL = """
select u.line, u.col, u.reference_name, n.file_path, n.language, n.qualified_name, n.end_line
from unresolved_refs u join nodes n on n.id = u.from_node_id
where u.reference_kind = 'calls'"""


def tail(name: str) -> str:
    name = name.rstrip("()")
    for sep in SEPARATORS:
        name = name.rsplit(sep, 1)[-1]
    return name.split("(")[0].split("<")[0]


def split(name: str) -> list[str]:
    for sep in SEPARATORS:
        name = name.replace(sep, " ")
    return name.split()


def wilson(k: int, n: int) -> tuple[float, float]:
    if n == 0:
        return (0.0, 0.0)
    z, p = 1.96, k / n
    centre = (p + z * z / (2 * n)) / (1 + z * z / n)
    half = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / (1 + z * z / n)
    return (max(0.0, centre - half), min(1.0, centre + half))


class Oracle:
    """SCIP occurrences and definitions, columns in characters."""

    def __init__(self, root: Path, index: Path):
        self.root = root
        self.lines: dict[str, list[str]] = {}
        # (start, token, symbol, text after the token) per zero-based line
        self.refs: dict[str, dict[int, list[tuple[int, str, str, str]]]] = {}
        self.defs: dict[str, list[tuple[str, int, int, str]]] = collections.defaultdict(list)
        self.related: dict[str, set[str]] = collections.defaultdict(set)
        for doc in scip.read(str(index)):
            text = self.source(doc.path)
            utf16 = doc.position_encoding == scip.UTF16 or (
                doc.position_encoding == 0 and doc.path.endswith((".ts", ".tsx", ".js", ".jsx", ".py"))
            )
            by_line = self.refs.setdefault(doc.path, collections.defaultdict(list))
            for occ in doc.occurrences:
                if not occ.symbol or occ.line >= len(text):
                    continue
                line = text[occ.line]
                start, end = (
                    (_from_utf16(line, occ.start), _from_utf16(line, occ.end))
                    if utf16
                    else (_from_utf8(line, occ.start), _from_utf8(line, occ.end))
                )
                token = line[start:end] if occ.end_line == occ.line else line[start:]
                symbol = self.key(doc.path, occ.symbol)
                if occ.is_definition:
                    self.defs[symbol].append((doc.path, occ.line, start, token))
                else:
                    by_line[occ.line].append((start, token, symbol, line[end:].lstrip()))
            for info in doc.symbols:
                for target, is_ref, is_impl, _ in info.relationships:
                    if is_ref or is_impl:
                        a, b = self.key(doc.path, info.symbol), self.key(doc.path, target)
                        self.related[a].add(b)
                        self.related[b].add(a)
        self.project_packages = {package(sym) for sym in self.defs if "#local " not in sym}
        self.defs_by_file: dict[str, list[tuple[str, int, str]]] = collections.defaultdict(list)
        for sym, sites in self.defs.items():
            for path, line, _, token in sites:
                self.defs_by_file[path].append((sym, line, token))
        for line_map in self.refs.values():
            for occs in line_map.values():
                occs.sort()

    @staticmethod
    def key(path: str, symbol: str) -> str:
        return f"{path}#{symbol}" if symbol.startswith("local ") else symbol

    def source(self, path: str) -> list[str]:
        if path not in self.lines:
            try:
                self.lines[path] = (self.root / path).read_text(errors="replace").splitlines()
            except OSError:
                self.lines[path] = []
        return self.lines[path]

    def site(self, path: str, line: int, col: int, last_line: int, name: str, shapes=CALL_SHAPES) -> str | None:
        """The symbol of the first reference to `name` followed by one of `shapes` at/after (line, col), zero-based."""
        by_line = self.refs.get(path)
        if by_line is None:
            return None
        text = self.source(path)
        col = _from_utf8(text[line], col) if line < len(text) else col
        for current in range(line, min(last_line, line + WINDOW) + 1):
            for start, token, symbol, after in by_line.get(current, ()):
                if token == name and (current > line or start >= col) and after.startswith(shapes):
                    return symbol
        return None

    def target_symbols(self, path: str, start: int, end: int, name: str) -> set[str]:
        """Oracle symbols defined as `name` in a target node's span (zero-based lines)."""
        return {sym for sym, line, token in self.defs_by_file.get(path, ()) if start <= line <= end and token == name}


def package(symbol: str) -> str:
    """`<scheme> <manager> <name> <version>` of a global SCIP symbol."""
    return " ".join(symbol.split(" ", 4)[:4])


def _from_utf8(line: str, col: int) -> int:
    return len(line.encode()[:col].decode(errors="ignore"))


def _from_utf16(line: str, col: int) -> int:
    return len(line.encode("utf-16-le")[: col * 2].decode("utf-16-le", errors="ignore"))


def verdict(
    oracle: Oracle, db: sqlite3.Connection, symbol: str | None, target: dict | None, in_index: bool
) -> tuple[str, str]:
    if not in_index:
        return "unjudged", "file not in the SCIP index"
    if symbol is None:
        return "unjudged", "no oracle occurrence at the site"
    defs = oracle.defs.get(symbol)
    if not defs and "#local " in symbol:
        return "unjudged", "oracle left the name local and undefined"
    where = ", ".join(f"{path}:{line + 1}" for path, line, _, _ in defs[:3]) if defs else symbol
    if not defs and package(symbol) in oracle.project_packages:
        # A project item without a definition site: a macro expansion, generated code, an unresolved import.
        # Only a target the oracle defines as something else is known to be wrong.
        mine = target and oracle.target_symbols(target["file"], target["start"] - 1, target["end"] - 1, target["name"])
        if mine and symbol not in mine:
            return "wrong", where
        return "unjudged", "project symbol without a definition site"
    if target is None:
        return ("project" if defs else "external"), where
    qualified, name = target["qualified_name"], target["name"]
    owner = tail(qualified[: -len(name)].rstrip(":.\\#->")) if qualified.endswith(name) else ""
    for path, line, _, token in defs or ():
        if path != target["file"]:
            continue
        inside = target["start"] - 1 <= line <= target["end"] - 1
        # `export const f =\n  (x) => …`: the node starts at the value, the name sits above it.
        if token == target["name"] and target["start"] - 3 <= line <= target["end"] - 1:
            return "correct", where
        if inside and target["kind"] in CLASS_KINDS and token in CONSTRUCTOR_NAMES:
            return "correct", where
        if target["name"] in CONSTRUCTOR_NAMES and token == owner:
            return "correct", where
    mine = oracle.target_symbols(target["file"], target["start"] - 1, target["end"] - 1, target["name"])
    if any(symbol in oracle.related[m] for m in mine):
        return "dispatch", where
    if not defs:
        return "external", where
    if target["kind"] == "method" and any(
        token == target["name"] and {k for (k,) in db.execute(OWNER_SQL, (path, token, line + 1))} & ABSTRACT_OWNERS
        for path, line, _, token in defs
    ):
        return "abstract", where
    return "wrong", where


def copy_tree(src: Path, dest: Path) -> None:
    shutil.rmtree(dest, ignore_errors=True)
    dest.mkdir(parents=True)
    files = subprocess.run(
        ["git", "-C", str(src), "ls-files", "-z", "--recurse-submodules"], capture_output=True, check=True
    ).stdout
    subprocess.run(["rsync", "-a", "--from0", "--files-from=-", f"{src}/", f"{dest}/"], input=files, check=True)
    for root, dirs, _ in os.walk(src):
        if "node_modules" in dirs:
            rel = Path(root).relative_to(src) / "node_modules"
            (dest / rel).parent.mkdir(parents=True, exist_ok=True)
            if not (dest / rel).exists():
                (dest / rel).symlink_to(Path(root) / "node_modules")
        dirs[:] = [d for d in dirs if d not in ("node_modules", ".git", "target")]


def run(args: argparse.Namespace) -> None:
    work = Path(args.work) / args.name
    tree = work / "src"
    if not args.reuse:
        copy_tree(Path(args.src).expanduser().resolve(), tree)
        env = {**os.environ, **INDEX_ENV, "CODEGRAPH_HOME": str(work / "home")}
        shutil.rmtree(tree / ".codegraph", ignore_errors=True)
        p = subprocess.run([args.bin, "init", str(tree)], env=env, capture_output=True, text=True)
        if p.returncode:
            sys.exit(f"codegraph init failed:\n{p.stdout[-2000:]}\n{p.stderr[-2000:]}")
        command = (args.oracle or ORACLES[args.lang]).replace("{out}", shlex.quote(str(work / "index.scip")))
        with open(work / "oracle.log", "w") as log:
            p = subprocess.run(command, shell=True, cwd=tree, stdout=log, stderr=subprocess.STDOUT)
        if p.returncode or not (work / "index.scip").exists():
            sys.exit(f"oracle failed ({command}); see {work / 'oracle.log'}")
    judge(work, tree, args.lang)


def judge(work: Path, tree: Path, lang: str) -> None:
    oracle = Oracle(tree, work / "index.scip")
    db = sqlite3.connect(f"file:{tree / '.codegraph' / 'codegraph.db'}?mode=ro", uri=True)
    languages = SOURCE_LANGUAGES[lang]
    counts: dict = collections.defaultdict(collections.Counter)
    root = tree.resolve()

    @functools.cache
    def real(path: str) -> str:
        """The path SCIP knows a file by: codegraph may index it through a symlinked directory."""
        return os.path.relpath((root / path).resolve(), root)

    with open(work / "edges.jsonl", "w") as out:
        for row in db.execute(EDGES_SQL):
            (line, col, by, conf, ref, sfile, slang, sqn, send, tname, tqn, tkind, tfile, tstart, tend) = row
            if slang not in languages:
                continue
            sfile, tfile = real(sfile), real(tfile)
            name = tail(ref) if ref else tname
            receiver = name != tname and tname in split(ref or "")
            if col is None:
                symbol = None
            elif receiver:
                symbol = oracle.site(sfile, line - 1, col, send - 1, tname, RECEIVER_SHAPES)
            else:
                symbol = oracle.site(sfile, line - 1, col, send - 1, name)
            target = {"name": tname, "qualified_name": tqn, "kind": tkind, "file": tfile, "start": tstart, "end": tend}
            v, detail = verdict(oracle, db, symbol, target, sfile in oracle.refs)
            if receiver and v != "unjudged":
                v = "receiver" if v == "correct" else "receiver-wrong"
            strategy = f"{by}@{conf:.2f}" if conf is not None else by
            counts[(slang, by, strategy)][v] += 1
            out.write(
                json.dumps(
                    {
                        "site": f"{sfile}:{line}:{col}",
                        "lang": slang,
                        "resolvedBy": by,
                        "confidence": conf,
                        "reference": ref or name,
                        "caller": sqn,
                        "target": f"{tqn} ({tkind}) {tfile}:{tstart}",
                        "verdict": v,
                        "oracle": detail,
                    }
                )
                + "\n"
            )
        for line, col, ref, sfile, slang, sqn, send in db.execute(UNRESOLVED_SQL):
            if slang not in languages:
                continue
            sfile = real(sfile)
            symbol = oracle.site(sfile, line - 1, col, send - 1, tail(ref))
            v, detail = verdict(oracle, db, symbol, None, sfile in oracle.refs)
            counts[(slang, "(unresolved)", "(unresolved)")][v] += 1
            out.write(
                json.dumps(
                    {
                        "site": f"{sfile}:{line}:{col}",
                        "lang": slang,
                        "resolvedBy": "(unresolved)",
                        "reference": ref,
                        "caller": sqn,
                        "verdict": v,
                        "oracle": detail,
                    }
                )
                + "\n"
            )
    summary = [{"lang": k[0], "resolvedBy": k[1], "strategy": k[2], **c} for k, c in sorted(counts.items())]
    (work / "summary.json").write_text(json.dumps(summary, indent=1))
    print_tables([work])


def print_tables(works: list[Path]) -> None:
    rows: dict = collections.defaultdict(collections.Counter)
    for work in works:
        for r in json.loads((work / "summary.json").read_text()):
            c = collections.Counter({k: v for k, v in r.items() if isinstance(v, int)})
            rows[(work.name, r["lang"], r["resolvedBy"], "")] += c
            rows[(work.name, r["lang"], r["resolvedBy"], r["strategy"])] += c
    print(
        "| corpus | lang | strategy | edges | judged | correct | dispatch | abstract | wrong | external "
        "| precision (95% CI) | +dispatch | receiver ok/wrong |"
    )
    print("|---|---|---|---:|---:|---:|---:|---:|---:|---:|---|---:|---|")
    for (corpus, lang, by, strategy), c in sorted(rows.items()):
        if strategy and strategy == by:
            continue
        total = sum(c.values())
        judged = sum(c[k] for k in ("correct", "dispatch", "abstract", "wrong", "external", "project"))
        if by == "(unresolved)":
            print(
                f"| {corpus} | {lang} | (unresolved) | {total} | {judged} | | | | missed {c['project']} "
                f"| {c['external']} | | | |"
            )
            continue
        good = c["correct"]
        lo, hi = wilson(good, judged)
        p = f"{good / judged:.1%} ({lo:.1%}-{hi:.1%})" if judged else "-"
        lenient = f"{(good + c['dispatch']) / judged:.1%}" if judged else "-"
        label = f"&nbsp;&nbsp;{strategy}" if strategy else f"**{by}**"
        receiver = f"{c['receiver']}/{c['receiver-wrong']}" if c["receiver"] + c["receiver-wrong"] else ""
        print(
            f"| {corpus} | {lang} | {label} | {total} | {judged} | {good} | {c['dispatch']} | {c['abstract']} "
            f"| {c['wrong']} | {c['external']} | {p} | {lenient} | {receiver} |"
        )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    r = sub.add_parser("run")
    r.add_argument("--bin", required=True)
    r.add_argument("--lang", required=True, choices=sorted(ORACLES))
    r.add_argument("--src", required=True)
    r.add_argument("--name", required=True)
    r.add_argument("--work", default="/tmp/cg-precision")
    r.add_argument("--oracle", help="indexer command run in the copy; {out} is the SCIP path")
    r.add_argument("--reuse", action="store_true", help="judge the existing index and SCIP again")
    p = sub.add_parser("report")
    p.add_argument("works", nargs="+")
    args = parser.parse_args()
    if args.command == "run":
        args.bin = os.path.abspath(args.bin)
        run(args)
    else:
        print_tables([Path(w) for w in args.works])


if __name__ == "__main__":
    main()
