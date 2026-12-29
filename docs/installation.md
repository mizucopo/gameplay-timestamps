# OS 別の導入・更新ガイド

## Homebrew（Apple Silicon Mac）

[Homebrew](https://brew.sh/ja/) を用意し、ターミナルで次のコマンドを実行します。

```sh
brew install --cask mizucopo/tap/gameplay-timestamps
```

Tap の追加が必要な場合は `brew tap mizucopo/tap` を実行してから再試行します。信頼の確認を求められたら、[配布元の Cask](https://github.com/mizucopo/homebrew-tap/blob/main/Casks/gameplay-timestamps.rb) を確認し、表示された `brew trust` の案内に従ってください。

Finder の「アプリケーション」から `Gameplay Timestamps.app` を開き、[初回起動と使い方](#初回起動と使い方)に進みます。

FFmpeg（`ffmpeg` と `ffprobe`）も一緒にインストールされるため、別途用意する必要はありません。自動検出できない場合は、[動画処理の設定](#ffmpeg-の準備)で各実行ファイルを指定してください。

更新するときはアプリを終了してから実行します。

```sh
brew update
brew upgrade --cask mizucopo/tap/gameplay-timestamps
```

## GitHub Releases の ZIP

[最新安定版の Assets](https://github.com/mizucopo/gameplay-timestamps/releases/latest) から、お使いの PC に合う `gameplay-timestamps-<バージョン>-<対象環境>.zip` をダウンロードします。GitHub が表示する「Source code」には起動用のアプリが入っていません。

ZIP 版では [FFmpeg](https://ffmpeg.org/download.html) を別途用意してください。Windows と macOS では ZIP を新しいフォルダに展開し、表のファイルを開きます。Linux では ZIP を展開せずに、表のリンクから起動手順に進んでください。

| OS                     | ZIP の末尾          | 展開後に起動するファイル                         |
| ---------------------- | ------------------- | ------------------------------------------------ |
| Windows x64            | `windows-x64.zip`   | `gameplay-timestamps.exe`                        |
| Windows ARM64          | `windows-arm64.zip` | `gameplay-timestamps.exe`                        |
| macOS（Apple Silicon） | `macos-arm64.zip`   | `Gameplay Timestamps.app`                        |
| Linux x86_64           | `linux-x86_64.zip`  | [`.AppImage` ファイル](#linux-x86_64-で起動する) |

## 初回起動と使い方

macOS 版は Homebrew、ZIP ともにアドホック署名で、Apple の公証を受けていません。初回起動時に開発元を確認できないと表示された場合は、入手先を確認してから [Apple の案内](https://support.apple.com/ja-jp/102445)に従ってください。

「動画を開く」で MP4 を選び、記録したい場面で「現在位置に追加」を押すと、マーカーを追加できます。ここまでの操作に AI サーバーや API キーは不要です。

| 用途                                                                       | [`ffmpeg` / `ffprobe`](#ffmpeg-の準備) | [画像入力対応のローカル AI サーバー](user-guide.md#解析環境の設定) | Gemini API キー      |
| -------------------------------------------------------------------------- | -------------------------------------- | ------------------------------------------------------------------ | -------------------- |
| 動画を開く                                                                 | `ffprobe` が必要                       | 不要                                                               | 不要                 |
| [タイムスタンプを自動解析する](user-guide.md#タイムスタンプを作成する)     | 両方必要                               | 必要                                                               | 不要                 |
| [YouTube サムネイルを作成する](user-guide.md#youtube-サムネイルを作成する) | 両方必要                               | 不要                                                               | 必要（課金設定済み） |

**サムネイルはタイムスタンプを自動解析せずに作成できます。** Gemini API キーを設定して動画を開いたら、「サムネイル」で「おすすめから作成」または「現在位置から作成」を選べます。

## FFmpeg の準備

動画を開くときは、`ffprobe` で動画の長さと開始時刻を調べます。タイムラインのコマ画像と音声波形を表示するには `ffmpeg` も必要です。

パスが空欄の場合は、まずアプリの `PATH` から探します。Apple Silicon Mac で見つからなければ、Homebrew の標準の場所（`/opt/homebrew/bin/ffmpeg` と `/opt/homebrew/bin/ffprobe`）も探します。

自動検出できない場合は、右上の歯車を押し、「動画処理」の「ffmpeg のパス」「ffprobe のパス」に各実行ファイルを指定します。

「参照…」の横のプラグを押すと、入力したパスまたは自動検出先で `-version` を実行します。ツール名とバージョン、または失敗した理由を欄の下に表示します。この確認で動画を処理したり、検出したパスを設定に書き込んだりすることはありません。

## Linux x86_64 で起動する

Ubuntu 22.04 では、ZIP の展開用に `unzip`、アプリの起動用に WebKitGTK 4.1 と GTK 3、H.264／AAC の MP4 プレビュー用に GStreamer プラグインを用意します。

```sh
sudo apt install unzip libwebkit2gtk-4.1-0 libgtk-3-0 \
  gstreamer1.0-plugins-good gstreamer1.0-libav
```

自動解析やサムネイル作成には FFmpeg 6.1 以降の `ffmpeg` と `ffprobe` を用意してください。Ubuntu 22.04 標準の FFmpeg 4.4 には、画像の抽出に使う `-fps_mode` がありません。

ZIP を保存したディレクトリで、次の `<バージョン>` をダウンロードした版に置き換えて実行します。ZIP を新しいディレクトリに展開してから、中の AppImage を起動します。

```sh
zip='gameplay-timestamps-<バージョン>-linux-x86_64.zip'
mkdir "${zip%.zip}" && unzip "$zip" -d "${zip%.zip}" && cd "${zip%.zip}" &&
  chmod +x ./*.AppImage && APPIMAGE_EXTRACT_AND_RUN=1 ./*.AppImage
```

## ZIP 版を更新する

ZIP 版は起動時に最新の安定版を確認します。設定画面右下のバージョン番号にカーソルを合わせて「新しいバージョンを確認」と表示されたら、クリックして[手動で更新を確認](tauri-updater.md#手動で更新を確認する)できます。動画を開いている間やゲーム名が入力されている間は新版の案内を保留するため、作業を始める前に確認してください。

更新画面で「ダウンロード」を選び、ZIP を保存します。作業を保存してアプリを終了し、[OS 別の手順](#github-releases-の-zip)に従って新しい版を展開・起動してください。アプリの自動置換や再起動はありません。[保存に失敗したときの確認事項](tauri-updater.md#保存と失敗時の動作)

## 関連文書

- [配布 ZIP の更新と保存](tauri-updater.md)
