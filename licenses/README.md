# 配布物の第三者ライセンス

`THIRD-PARTY-NOTICES.txt` に、配布対象の Rust ランタイム依存とフロントエンドで使う `@tauri-apps/api` と `@tauri-apps/plugin-updater` のライセンスを記録します。配布物を作る CI は、ビルドに使う Rust ツールチェーンの標準ライブラリ著作権表示を追記します。FFmpeg などの外部コマンドは別途インストールします。

依存関係を更新したら、リポジトリのルートで Cargo About 0.9.3 とロック済み依存を使って更新します。

```sh
npm ci
cargo about generate --manifest-path src-tauri/Cargo.toml \
  --config licenses/about.toml --locked --format json -o /tmp/gameplay-about.json
python3 -I scripts/render-distribution-notices.py </tmp/gameplay-about.json \
  >licenses/THIRD-PARTY-NOTICES.txt
```

Cargo About がアプリ自身の2クレート以外でライセンスを確定できない場合は、配布元にあるライセンスと版を確認してから更新してください。
