# Markdown documents

`src/extraction/markdown/` makes Markdown files first-class. The pieces:

**Sections.** Each heading is a `Section` node, nested by level and spanning
up to the next heading of its level or higher. Its `docstring` is its first
paragraph, which is what search reads. A file named `NNNN-slug.md`
(rust-lang/rfcs) is also a `Module` named `RFC NNNN`, and each `Feature Name:`
in its header becomes a `Constant` named `x`, qualified `…::feature(x)`.

**Doc examples.** A fenced block with a language tag (or rustdoc's bare ```` ```ignore ````)
runs through that language's extractor. An untagged block
counts as Rust only if it contains Rust keywords AND parses with no error.
That matches rustdoc/mdBook, and the parse check keeps grammar sketches and
shell sessions out. Doc-example nodes live inside their section with document
lines/bytes, and every node from a `.md` file is `language: markdown`.

**Kept out of code.** `QueryBuilder::get_all_nodes` (used by resolution and
the analysis bridge) skips markdown nodes, and a block's own references are
dropped. So a README's `fn spawn` is never a call target, and search ranks doc
examples 30 below code (`node_bonus`).

**Citations.** References are named `rfc:N` (`RFC 2585`, `RFC #2585`,
`rust-lang/rfcs#N`, RFC URLs), `doc:path[#anchor]` (relative `.md` links, with
dots written `%2E`) and `feature:x` (`feature(x)`, "feature gate `x`", and
Rust `#![feature(x)]` via `languages/rust.rs`).
`markdown::links::resolve_document_links` binds them before general
resolution, which never sees them. `#L12` in a link resolves to the innermost
section holding line 12, `#slug` to the heading with that slug. Edges carry
`referenceName`, so re-indexing a target restores and relinks them. The scope
is everything when a document changed, otherwise just the changed files.

**Bounds.** Per file: 2,000 headings, 256 blocks / 64 KiB each / 1 MiB total,
4,000 example nodes, 4,000 references (first mention per section). Each pass
is linear; a reference finds its section by binary search. The link pass reads
at most 500k refs per prefix, with a 20 s deadline.

Explore seeds `RFC N` queries with that RFC's best-matching sections
(`explore/seed.rs`).
