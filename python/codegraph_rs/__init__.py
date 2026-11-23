"""In-process, read-only SQL over a project's codegraph index.

    >>> import codegraph_rs as cg
    >>> rows = cg.query(".", "SELECT caller, caller_file, line FROM calls WHERE callee = 'spawn'")
    >>> rows[0]["caller"]

The tables, views and functions are the `codegraph query` CLI's.
"""
from __future__ import annotations

import json
from typing import Any, Dict, List

from ._native import __version__, query_json

__all__ = ["query", "Rows", "__version__"]


class Rows(list):
    """The rows as dicts; ``columns`` in order, ``truncated`` and ``timed_out``
    when the statement stopped early."""

    columns: List[str]
    truncated: bool
    timed_out: bool


def query(path: str, sql: str, *, limit: int = 1000, timeout: float = 60.0) -> Rows:
    """Run one read-only SQL statement on the index of the project holding ``path``."""
    answer: Dict[str, Any] = json.loads(query_json(path, sql, limit, timeout))
    columns = answer["columns"]
    rows = Rows(dict(zip(columns, row)) for row in answer["rows"])
    rows.columns = columns
    rows.truncated = bool(answer.get("truncated"))
    rows.timed_out = bool(answer.get("timedOut"))
    return rows
