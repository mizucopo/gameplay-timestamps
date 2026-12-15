# Rust guidance

Read `.codex/languages/typescript.md` for the Tauri quality gate, including Rust-only shell changes. It runs the Rust checks against `src-tauri/Cargo.toml`.

Run the Rust quality checks from the repository root:

```bash
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets --all-features
```

See [language configuration](../../docs/language-configuration.md) for the boundary between the shared baseline and project settings.
