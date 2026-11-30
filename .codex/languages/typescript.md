# TypeScript guidance

## Tauri

- Frontend sources live in `src/`; the Rust application shell lives in `src-tauri/`.
- Treat `dist/` and `src-tauri/target/` as generated output.
- Run the Tauri quality gate from the repository root for frontend or Rust shell changes:
- Follow `.codex/languages/rust.md` for the additional checks on the root Rust CLI.

```bash
npm run check
```

See [language configuration](../../docs/language-configuration.md) for the boundary between the shared baseline and project settings.
