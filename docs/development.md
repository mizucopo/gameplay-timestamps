# 開発環境と品質チェック

[`.node-version`](../.node-version) で指定した Node.js 26 LTS の最新パッチ版と、OS ごとの [Tauri 開発環境](https://v2.tauri.app/start/prerequisites/) を用意し、リポジトリのルートで実行します。

```sh
npm ci
npm run tauri dev
```

アプリの品質チェックは `npm run check`、ビルドは `npm run tauri build` です。ルートの Rust ライブラリと[精度評価ツール](evaluation.md)のテストは `cargo test --locked` で実行できます。FFmpeg と ffprobe が必要です。音声の前処理、評価、単体テストに Python は不要です。

ルートの Rust ライブラリを別プロジェクトから利用する場合は、[アプリの Cargo.toml](../src-tauri/Cargo.toml) を参考に、パッケージ `gameplay-timestamps-core` を `gameplay-timestamps` という名前でパス依存に指定します。Rust コードでは `gameplay_timestamps` として参照できます。

### OS ごとの API キー保存を検証する

通常の `npm run check` ではメモリ上の偽ストアを使います。PR のネイティブ検証では、macOS のキーチェーン、Linux の Secret Service、Windows の資格情報マネージャーでダミー値の保存、別プロセスでの復元、個別更新、最後の削除までを確認します。実行ごとに専用のサービス ID を作り、その ID の検証用項目だけを片付けます。

手元で実行する場合はテスト用の OS ユーザーを使ってください。Linux では `dbus-run-session` と `gnome-keyring-daemon` が必要です。テストが専用のセッションを起動し、Secret Service がない場合の動作も確認します。

```sh
cargo test --locked --manifest-path src-tauri/Cargo.toml --test credential_native -- --ignored
```

## 関連文書

- [言語の共通設定](language-configuration.md)
  - [TypeScript と Tauri のチェック](../.codex/languages/typescript.md)
  - [Rust のセットアップ](../.codex/languages/rust.md)
- [Tauri GUI の組み込み](tauri-gui.md)
- [認証情報の保管](tauri-credentials.md)
- [ネイティブ PR 検証](native-pr-checks.md)
  - [依存関係のセキュリティ検査](security-checks.md)
- [配布ライセンスの説明](../licenses/README.md)
- [評価素材の説明](../tests/fixtures/evaluation/README.md)
