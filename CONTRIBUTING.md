# Contributing to Codegraph

Thank you for your interest in contributing to codegraph! This document provides guidelines and information for contributors.

## Getting Started

### Prerequisites

- Rust 1.75 or later
- Python 3.10+ (for Python bindings)
- Node.js 18+ (for tree-sitter grammar building)

### Building from Source

```bash
git clone https://github.com/anthropics/codegraph-rs.git
cd codegraph-rs
cargo build
```

### Running Tests

```bash
# Run all Rust tests
cargo test

# Run library tests only (faster)
cargo test --lib

# Run with a specific test name
cargo test test_name
```

### Building Python Bindings

```bash
cd python
pip install -e .
```

## Project Structure

```
codegraph-rs/
├── src/
│   ├── bin/codegraph/     # CLI binary
│   ├── mcp/               # MCP server and tools
│   │   └── tools/         # Individual tool implementations
│   ├── extraction/        # Language extractors (tree-sitter based)
│   │   └── languages/     # Per-language extraction configs
│   ├── federation/        # Cross-project graph federation
│   └── types.rs           # Core data types (Node, Edge, etc.)
├── python/                # Python bindings (codegraph_rs)
├── tests/                 # Integration tests
└── tools/                 # Development utilities
```

## Areas for Contribution

### Language Support

Codegraph uses tree-sitter for parsing. Each language has an extractor in `src/extraction/languages/`. Common improvements:

- **Missing call edges**: ORM calls like `User::find()` in PHP/Laravel or `Model.objects.get()` in Django aren't captured because they're dynamically resolved. Contributions that add framework-specific patterns are welcome.
- **Import resolution**: Some languages have complex import systems (Python relative imports, TypeScript path aliases) that need special handling.
- **New languages**: Adding support for a new tree-sitter grammar.

### MCP Tools

The MCP tools in `src/mcp/tools/` provide the interface for AI agents. Each tool returns structured JSON alongside human-readable text.

Key files:
- `src/mcp/tools/graph/calls.rs` - callers/callees implementation
- `src/mcp/tools/graph/search.rs` - symbol search
- `src/mcp/tools/output/rows.rs` - output row types (SymbolRef, SymbolRow)

### Python Bindings

The `python/` directory contains the `codegraph_rs` package that wraps the Rust MCP tools for use in Python scripts.

## Code Style

### Rust

- Run `cargo fmt --all` before committing
- Run `cargo clippy --all-targets` and address warnings
- Follow the existing code style in each module
- Add doc comments (`///`) for public items

### Commits

- Use conventional commit format: `type(scope): description`
  - Types: `feat`, `fix`, `docs`, `refactor`, `test`, `chore`
  - Scopes: `mcp`, `extraction`, `cli`, `python`, `federation`
- Keep commits focused on a single change
- Write clear commit messages explaining *why*, not just *what*

Examples:
```
feat(mcp): include container in SymbolRef for callers/callees output
fix(extraction): resolve PHP static method calls to correct class
docs: add CONTRIBUTING.md with development guidelines
```

## Pull Requests

1. Fork the repository
2. Create a feature branch from `master`
3. Make your changes with tests
4. Run `cargo test` and `cargo clippy`
5. Submit a PR with a clear description

### PR Checklist

- [ ] Tests pass locally (`cargo test`)
- [ ] Code is formatted (`cargo fmt --all`)
- [ ] No clippy warnings (`cargo clippy --all-targets`)
- [ ] Commit messages follow conventional format
- [ ] PR description explains the change and motivation

## Testing

### Unit Tests

Most modules have inline `#[cfg(test)]` modules. Add tests near the code they test:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn my_function_handles_edge_case() {
        // ...
    }
}
```

### Integration Tests

Integration tests in `tests/` verify end-to-end behavior. These index real code and check the resulting graph.

### Snapshot Tests

Some tests use snapshot testing. If you intentionally change output format:

```bash
UPDATE_SNAPSHOTS=1 cargo test
```

## Questions?

- Open a [Discussion](https://github.com/anthropics/codegraph-rs/discussions) for questions
- Check existing issues before opening a new one
- Tag issues with appropriate labels
