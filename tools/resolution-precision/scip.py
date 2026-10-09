"""Minimal SCIP reader: the fields the precision harness needs.

SCIP (https://github.com/sourcegraph/scip) is one protobuf message. Fields
are walked by hand; unknown ones are skipped.
"""

from __future__ import annotations

from dataclasses import dataclass, field

ROLE_DEFINITION = 1
UTF16 = 2


def _varint(buf: bytes, i: int) -> tuple[int, int]:
    shift = result = 0
    while True:
        b = buf[i]
        i += 1
        result |= (b & 0x7F) << shift
        if b < 0x80:
            return result, i
        shift += 7


def _fields(buf: bytes):
    """Yield (field number, wire type, value) for one message."""
    i, n = 0, len(buf)
    while i < n:
        key, i = _varint(buf, i)
        number, wire = key >> 3, key & 7
        if wire == 0:
            value, i = _varint(buf, i)
        elif wire == 2:
            size, i = _varint(buf, i)
            value = buf[i : i + size]
            i += size
        elif wire == 1:
            value = buf[i : i + 8]
            i += 8
        elif wire == 5:
            value = buf[i : i + 4]
            i += 4
        else:
            raise ValueError(f"unsupported wire type {wire}")
        yield number, wire, value


def _packed(buf: bytes) -> list[int]:
    out, i = [], 0
    while i < len(buf):
        v, i = _varint(buf, i)
        out.append(v)
    return out


@dataclass
class Occurrence:
    line: int  # zero-based
    start: int  # in the document's position encoding
    end_line: int
    end: int
    symbol: str
    roles: int

    @property
    def is_definition(self) -> bool:
        return bool(self.roles & ROLE_DEFINITION)


@dataclass
class Symbol:
    symbol: str
    kind: int = 0
    display_name: str = ""
    # (target symbol, is_reference, is_implementation, is_definition)
    relationships: list[tuple[str, bool, bool, bool]] = field(default_factory=list)


@dataclass
class Document:
    path: str
    position_encoding: int = 0
    occurrences: list[Occurrence] = field(default_factory=list)
    symbols: list[Symbol] = field(default_factory=list)


def _occurrence(buf: bytes) -> Occurrence:
    rng, symbol, roles = [], "", 0
    for number, wire, value in _fields(buf):
        if number == 1:
            rng = _packed(value) if wire == 2 else rng + [value]
        elif number == 2:
            symbol = value.decode()
        elif number == 3:
            roles = value
    if len(rng) == 3:
        return Occurrence(rng[0], rng[1], rng[0], rng[2], symbol, roles)
    return Occurrence(rng[0], rng[1], rng[2], rng[3], symbol, roles)


def _symbol(buf: bytes) -> Symbol:
    info = Symbol("")
    for number, _, value in _fields(buf):
        if number == 1:
            info.symbol = value.decode()
        elif number == 5:
            info.kind = value
        elif number == 6:
            info.display_name = value.decode()
        elif number == 4:
            rel = dict.fromkeys((1, 2, 3, 5), None)
            for n, _, v in _fields(value):
                rel[n] = v
            info.relationships.append(((rel[1] or b"").decode(), bool(rel[2]), bool(rel[3]), bool(rel[5])))
    return info


def _document(buf: bytes) -> Document:
    doc = Document("")
    for number, _, value in _fields(buf):
        if number == 1:
            doc.path = value.decode()
        elif number == 2:
            doc.occurrences.append(_occurrence(value))
        elif number == 3:
            doc.symbols.append(_symbol(value))
        elif number == 6:
            doc.position_encoding = value
    return doc


def read(path: str) -> list[Document]:
    with open(path, "rb") as f:
        buf = f.read()
    return [_document(value) for number, _, value in _fields(buf) if number == 2]
