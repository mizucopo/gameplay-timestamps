# Gameplay Timestamps

ゲーム録画から YouTube の日本語タイムスタンプとサムネイルを作る Tauri デスクトップアプリです。MP4 の映像を走査し、出来事の開始位置と判定の根拠を示す時刻・画像を保存できます。

![Gameplay Timestamps のメイン画面。左に動画プレビュー、右にマーカー一覧、下に映像と音声波形のタイムライン（合成素材を使った実フロントエンドのブラウザ画面）](docs/images/main-window.png)

## インストール

Apple Silicon Mac は Homebrew で導入できます。

```sh
brew install --cask mizucopo/tap/gameplay-timestamps
```

Windows x64／ARM64、macOS Apple Silicon、Linux x86_64 は [GitHub Releases](https://github.com/mizucopo/gameplay-timestamps/releases/latest) の環境別 ZIP からも導入できます。動画処理には FFmpeg／FFprobe が必要です（Homebrew 版の依存で導入）。OS 別の導入・更新ガイドで前提・起動手順を確認してください。

## タイムスタンプを作成する

1. 「動画を開く」で録画を選び、記録したい場面で「現在位置に追加」を押します。手動の編集には AI サーバーや API キーは不要です。
2. 自動で解析する場合は、画像入力対応のローカル AI サーバーを設定してゲーム名を入力し、「解析」を押します。
3. 一覧やタイムラインからマーカーを選ぶとプレビューが開始位置へ移動します。「根拠へ」で判定画像を確認し、時刻やラベルを修正できます。
4. 「概要欄をコピー」または「テキストを保存…」で出力します。生成結果は下書きとして、掲載したい場面、頭出し、名前・数値を確認してください。

動画ごとの編集内容と再生位置はこの PC に自動保存されます。元動画は変更しません。

## YouTube サムネイルを作成する

課金設定済みの Gemini API キーを設定して動画を開き、「サムネイル」で「おすすめから作成」または「現在位置から作成」を選びます。プレビューを確認し PNG／JPEG を保存できます。タイムスタンプの自動解析は不要です。サムネイル作成時のみ、必要な参照画像と補足が Gemini API へ送信されます。

詳細な設定・操作は利用ガイド、通信先・保存の仕組みと評価はアプリの仕組みを参照してください。

## ドキュメント

- [OS 別の導入・更新ガイド](docs/installation.md)
- [利用ガイド](docs/user-guide.md)
- [アプリの仕組み](docs/background-features.md)
- [開発環境と品質チェック](docs/development.md)
- [変更管理とリリース](docs/change-management.md)
