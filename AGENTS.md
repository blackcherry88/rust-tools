# AGENTS.md

Guidance for AI coding agents working in this repository. See [README.md](README.md) for layout and commands.

## Guiding principle

**Write beautiful, maintainable code.** Correct is the minimum; the goal is code that a reader understands at first glance and can change safely a year from now. When speed and clarity conflict, choose clarity.

## What "beautiful and maintainable" means here

### Structure
- **Small, focused units.** Each function does one thing; each module owns one concept. If a function needs a comment to separate its "phases", split it.
- **Thin binaries.** `tools/<name>/src/main.rs` parses arguments, calls library code, and reports errors. Logic lives in library modules (inside the tool crate, or in `crates/` when shared) where it can be tested.
- **Separate decisions from effects.** Keep pure logic (planning, parsing, deciding) apart from I/O (reading, copying, writing). Pure code is easy to test; I/O code should be boring.
- **Make illegal states unrepresentable.** Prefer enums and newtypes (`Sha256Digest`, `DateFolder`) over loose `String`s, `bool` flags, and `Option` soup.

### Naming and readability
- Names describe intent, not mechanics: `find_capture_date`, not `get_data2`.
- Prefer early returns and `?` over deep nesting.
- Prefer iterators and combinators when they read naturally; use a plain `for` loop when they don't.
- No magic numbers or strings; give them a named `const`.

### Errors
- Tools use `anyhow`; add context at each boundary: `.with_context(|| format!("reading {}", path.display()))`.
- Libraries that callers need to match on get a `thiserror` error type.
- Never `unwrap()`/`expect()` outside tests unless the invariant is proven locally and the `expect` message states it.

### Comments and docs
- Doc-comment every public item with *what* it does and any non-obvious contract.
- Inline comments explain *why*, never *what*. Delete comments that restate the code.

### Dependencies
- Prefer well-maintained, widely used crates over hand-rolled code for hard problems (hashing, metadata parsing, CLI parsing).
- Declare versions once in the root `[workspace.dependencies]`.

### Testing
- Unit-test pure logic next to the code (`#[cfg(test)] mod tests`).
- Test file-system behavior against temp directories (`tempfile`), never real user data.
- Test names read as sentences: `skips_file_already_present_in_destination`.

### Safety for file tools
- Tools that touch user files must never delete or overwrite data unless explicitly asked.
- Support a `--dry-run` that shows exactly what would happen.
- Write files atomically (write to a temp file in the same directory, then rename).

## Before finishing any change

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

All three must pass with no warnings. Do not silence a lint to make it pass unless the lint is genuinely wrong for that spot; if so, use a local `#[allow(...)]` with a short reason.
