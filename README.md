# rust-tools

Personal command-line tools written in Rust, organized as a single Cargo workspace.

## Layout

```
rust-tools/
├── Cargo.toml            # Workspace root: members, shared deps, lints, release profile
├── Cargo.lock            # Committed (this repo produces binaries)
├── rust-toolchain.toml   # Pins the stable toolchain + rustfmt/clippy
├── rustfmt.toml
├── crates/               # Library crates (shared utilities)
│   └── common/           # General-purpose helpers used by tools
└── tools/                # Binary crates (one directory per tool)
    ├── hello/            # Example tool; copy as a template
    └── photo-org/        # Organize photos/videos into yyyy-mm-dd folders
```

- **`tools/<name>/`** is one binary crate per tool. Keep `main.rs` thin: parse args, call into library code, report errors.
- **`crates/<name>/`** holds reusable libraries. Start with `common`; when a group of helpers grows (for example, file I/O, HTTP, or output formatting), split it into its own crate such as `crates/fsutil`.
- Every directory under `crates/` and `tools/` is a workspace member automatically, so nothing needs registering.

See [AGENTS.md](AGENTS.md) for the code-quality bar every change must meet.

## Tools

| Tool | Description |
|---|---|
| [photo-org](tools/photo-org/README.md) | Organize photos and videos into `yyyy-mm-dd` folders, skipping content duplicates |

## Common commands

```sh
cargo build                          # build everything
cargo run -p hello -- Alice          # run a tool
cargo test --workspace               # run all tests
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
cargo install --path tools/hello     # install a tool into ~/.cargo/bin
```

## Adding a new tool

```sh
cargo new tools/mytool
```

Then make `tools/mytool/Cargo.toml` inherit the workspace settings (see `tools/hello/Cargo.toml`):

```toml
[package]
name = "mytool"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true
publish.workspace = true

[dependencies]
anyhow.workspace = true
clap.workspace = true
common.workspace = true

[lints]
workspace = true
```

## Adding a new utility crate

```sh
cargo new --lib crates/myutil
```

Register it in the root `Cargo.toml` under `[workspace.dependencies]`:

```toml
myutil = { path = "crates/myutil" }
```

Tools then depend on it with `myutil.workspace = true`.

## Conventions

- **Dependencies**: declare versions once in the root `[workspace.dependencies]`. Member crates opt in with `foo.workspace = true`.
- **Errors**: tools use `anyhow`. If a library crate needs callers to match on specific error kinds, give it its own error type (for example, with `thiserror`).
- **Lints**: `clippy::pedantic` is on at warn level, and `unsafe_code` is forbidden workspace-wide. Relax a lint in the root `[workspace.lints]`, or locally with `#[allow(...)]`.
- **Release builds**: thin LTO, a single codegen unit, and stripped binaries make them small and fast.
- **Edition**: Rust 2024 (MSRV 1.85).
