# Rust guidance

Run commands from the repository root.

## Tauri

For a new app without `src-tauri/Cargo.lock`, run `cargo generate-lockfile --manifest-path src-tauri/Cargo.toml` and commit the lockfile.

Read `.codex/languages/typescript.md` for the Tauri quality gate, including Rust-only shell changes. It runs the Rust checks against `src-tauri/Cargo.toml`.

## Root Rust project

For a new project without a root `Cargo.lock`, run `cargo generate-lockfile` and commit the lockfile.
For a CLI, use `cargo run --locked` to run the default binary.

Run these checks for the root crate.

```bash
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets --all-features
```

See [language configuration](../../docs/language-configuration.md) for the boundary between the shared baseline and project settings.
