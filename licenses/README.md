# 配布物の第三者ライセンス

`THIRD-PARTY-NOTICES.txt` に、配布対象の Rust ランタイム依存とフロントエンドで使う `@tauri-apps/api` と `@tauri-apps/plugin-updater` のライセンスを記録します。配布物を作る CI は、ビルドに使う Rust ツールチェーンの標準ライブラリ著作権表示を追記します。FFmpeg などの外部コマンドは別途インストールします。

依存関係を更新したら、リポジトリのルートで Cargo About 0.9.3 とロック済み依存を使って更新します。

```sh
(
  set -e
  work=$(mktemp -d)
  npm ci
  cargo about generate --manifest-path src-tauri/Cargo.toml \
    --config licenses/about.toml --locked --format json -o "$work/about.json"
  python3 -I scripts/render-distribution-notices.py <"$work/about.json" >"$work/notices.txt"
  cp "$work/notices.txt" licenses/THIRD-PARTY-NOTICES.txt
  python3 -I tests/test_distribution_notices.py
  python3 -I .github/scripts/tauri-licenses.py stage "$work/licenses"
  python3 -I .github/scripts/tauri-licenses.py verify "$work/licenses"
)
```

Cargo About がアプリ自身の2クレート以外でライセンスを確定できない場合は、配布元にあるライセンスと版を確認してから更新してください。

## 著作権表記の確認

Cargo About が `<year>` などを含むひな形を返す場合は、生成スクリプトがクレートごとに原文を取得します。通常は展開済みの配布アーカイブを使います。たとえば Windows 関連クレートは `license-mit`、Tauri プラグインは `LICENSE_MIT` が出典です。`brotli-decompressor` はルートの BSD と `src/context.rs` の MIT の両方を収録し、`aws-lc-sys` は一覧末尾に複合ライセンスの全文を収録します。Apache 2.0 の付録にある `[yyyy]` などは適用例なので原文を維持します。

配布アーカイブに原文がない場合は、以下の手順で出典を確認します。

1. Cargo About の `manifest_path` と同じディレクトリの `.cargo_vcs_info.json` から `git.sha1` を取得し、`repository` のそのコミットでライセンスを確認します。
2. `rust-alloc-no-stdlib`、`dlopen2`、`webview2-rs` はルートの `LICENSE` と `upstream/<リポジトリ名>.txt` を照合します。`objc2` 系は `LICENSE.md` が MIT を選択肢に含め、著作権表記を提供していないため、その旨と出典を MIT 本文に添えます。年や著作権者をパッケージのメタデータから推測しません。
3. 同じ条件・原文を確認したコミットだけを生成スクリプトの `UPSTREAM` に追加します。異なる原文が必要なら版ごとに分けます。未確認のひな形やコミットがあると生成は失敗し、上記の手順では既存の一覧を上書きしません。
