# 録画ごとのタイムスタンプ評価

採点は生成後にローカルで行う。見本の掲載漏れと生成結果の誤検出を区別するため、録画を通して調べた区間と、見本を起点に個別に確認した出来事を別々に記録する。採点・比較はリポジトリのルートから Cargo で実行する。Rust のテストも含めて Python は不要。録画の解析や音声抽出のテストには FFmpeg と ffprobe を用意する。

各 Issue の評価記録に出てくる CLI やオプションは、評価時点の解析条件を記したもの。現行アプリの操作手順は [README](user-guide.md#タイムスタンプを作成する) を参照する。

## 録画と評価条件

最初に『冒険家エリオットの千年物語』Part5 を採点する。次に下表の全作品を録画別に集計し、見本の原文行数が合計 153 件か確認する。[Issue #4](https://github.com/mizucopo/gameplay-timestamps/issues/4)

| 録画                                                   | 見本の原文行数 |
| ------------------------------------------------------ | -------------: |
| 冒険家エリオットの千年物語 Part5                       |             24 |
| スプラトゥーン レイダース Part3                        |             10 |
| ユミアのアトリエ Part4                                 |             27 |
| ステラーブレイド Part4                                 |             23 |
| ドラゴンクエスト1&2 DQ2編 Part2                        |             16 |
| AI：ソムニウムファイル ニルヴァーナ イニシアチブ Part6 |             33 |
| ゼルダの伝説 知恵のかりもの Part3                      |             20 |

1. 録画、生成結果、採点資料の保存先を分ける。生成処理が読む素材は元動画と利用を許可した字幕・辞書だけにする。手作業の見本、採点票、対象動画の概要欄をプロンプト、辞書作成、文字起こしの補完に使わない。
2. 評価者に動画だけを渡し、選定済みの連続区間を始めから終わりまで見てもらう。選定時に見本の空白区間と最終行の後も含める。評価者には見本や生成結果を表示しない。各出来事の開始を許せる最早秒・最遅秒と、それを判断した画面の再生時刻を `blind.json` に記録する。導入が区間の外なら、その場面も見られるよう区間を広げる。
3. この記録を保存してから原文の見本を開く。原文は一字も直さず `original.txt` に保存する。見本にだけある出来事は映像で確認し、必要に応じて公式資料の表記と照合する。追加で確認した出来事を `verified.json` に保存し、原文の各行と照合する。表記の訂正や頭出しの修正理由は採点票の `note` に残す。
4. 同じ録画で、検証する条件を選ぶ。過去の4条件は、発話の追加あり／なし × 辞書あり／なし。それぞれの `timestamps.txt` と `evidence.jsonl`、根拠画像を別のディレクトリに保存する。録画を識別できるハッシュ、生成コミット、モデル、サンプリング設定、字幕・発話の取得状況、辞書の版を記録する。比較する条件以外は固定する。利用可能な発話が 0 件だった録画も、その旨を記す。
5. 各条件の開始秒・見出し・根拠画像を元映像と確認し、同じ出来事を指す行に同じイベント ID を付ける。言い換えも意味で対応付ける。再開した依頼、同一地点の別イベント、開始・終了、形態は区別する。同じ表示時刻や名称だけで同一と判断しない。
6. 開発中に使った録画は `development`、凍結した設定の確認は `validation` とする。汎用性の最終確認には、設計、調整、辞書の手修正、見本の参照のいずれにも使っていない録画をあらかじめ `holdout` に取り置く。7 本をすべて開発に使った場合は別の録画を使う。未使用の録画に原文見本がなくても、映像だけで決めた連続区間を採点できる。

### 現行版で条件をそろえる

- [解析環境の設定](user-guide.md#解析環境の設定)で接続先とモデル名を指定し、認証が必要な場合は解析用 API キーを入力する。OCR は Tesseract の `jpn+eng` に固定し、バージョンと言語データを記録する。推論や映像走査は実行間で共有しない。
- `audio: false` は既存字幕のみ、`true` は音声由来の発話を追加した条件とする。現在は音声認識を呼び出さない。比較には同じ録画のコピーを別々のフォルダに置き、一方に基準の字幕、もう一方に同じ字幕と確認済みの発話を合わせた同名の `.ja.srt` または `.ja.vtt` を用意する。動画内字幕も残したい場合は事前に抽出して合わせる。外部字幕が優先され、複数の字幕は自動で結合されない。発話を用意できなければ `false` だけで採点できる。過去の自動認識による結果とは区別する。
- `dictionary: false` は [Brave Search API キー](dictionary.md#検索先を設定する)を設定せず、[辞書の保存先](dictionary.md#辞書の保存先)が空の状態で実行する。キーを解除しても取得済みの語は残るため、評価専用の OS ユーザーやテスト用の `XDG_CACHE_HOME` を使い、普段の辞書と分ける。`true` は手動辞書のみ、取得済みを含む固定辞書、新規検索を許可した辞書を別の採点票に分ける。
- アプリで「解析」を実行し、「解析完了」の保存先から出力を取得する。辞書を固定する場合は各回の前に同じスナップショットに戻す。録画、モデル、辞書、OCR、字幕、版のうち比較項目だけを変えて、掲載の変化、開始位置、編集時間を別々に記録する。

同じ見本に複数の生成行が対応しそうなときや、開始時刻が離れているときは、見本と生成行の両方の再生位置を見直す。たとえば再開画面ならセーブ地点と作中の時代を、同じ相手との再戦なら直前の敗北とロードを照合し、根拠秒を `note` に残す。長い会話が後の依頼票に続いている場合は、導入から依頼名の表示までを一つの出来事として扱える。

概要欄の文字数上限に合わせて行を選んだ録画も、視聴者に渡す `timestamps.txt` を採点する。検出後の取捨選択でどの場面が省かれたかは `timestamps-full.txt` と `evidence-full.jsonl` で追跡できる。

## 採点資料

録画ごとに `case.json` を用意する。各パスはこのファイルの場所が基準。`duration_seconds` は元動画の長さを秒に切り上げた整数とする。以下はファイル構成を示す架空の短い録画の例。

```json
{
  "recording": "評価例 Part1",
  "duration_seconds": 90,
  "split": "development",
  "blind": "blind.json",
  "verified": "verified.json",
  "original": "original.txt",
  "reference_review": "original.tsv",
  "runs": [
    {
      "audio": true,
      "dictionary": true,
      "timestamps": "a1d1/timestamps.txt",
      "review": "a1d1/review.tsv"
    },
    {
      "audio": true,
      "dictionary": false,
      "timestamps": "a1d0/timestamps.txt",
      "review": "a1d0/review.tsv"
    },
    {
      "audio": false,
      "dictionary": true,
      "timestamps": "a0d1/timestamps.txt",
      "review": "a0d1/review.tsv"
    },
    {
      "audio": false,
      "dictionary": false,
      "timestamps": "a0d0/timestamps.txt",
      "review": "a0d0/review.tsv"
    }
  ]
}
```

`blind.json` の調査区間 `intervals` は開始秒を含み終了秒を含まない。イベントの開始許容範囲 `start` は両端を含む。調査済み区間で出来事が 0 件なら `events` は空配列でよい。通して判断できた区間がまだない録画は両方を空配列にし、個別に裏付けられた出来事だけを `verified.json` に残す。その場合、未対応行はすべて未調査になる。

```json
{
  "intervals": [
    [0, 30],
    [60, 90]
  ],
  "events": [
    { "id": "opening", "heading": "ゲーム開始", "start": [0, 0], "evidence": "0:00 タイトル画面" },
    {
      "id": "gate",
      "heading": "東門へ到着",
      "start": [10, 12],
      "evidence": "0:14 の地名表示とその直前の移動",
      "names": { "place": "東門" }
    }
  ]
}
```

`verified.json` は追加確認したイベントの配列で、各要素は `blind.json` のイベントと同じ形式。追加がなければ `case.json` の `verified` 項目を省ける。個別確認から、前後の区間全体を調査済みとは推定しない。`names` と `numbers` には採点したい固有名詞・数字を、イベント内で一意の欄名と確認済みの表記で記す。訂正した名称の出典 URL や目標欄の再生時刻を `evidence` に添える。

見本と各生成結果について、次のコマンドで空の照合用 TSV を一度ずつ作る。

```sh
cargo run --locked --example evaluate -- sheet /path/to/case/original.txt > /path/to/case/original.tsv
cargo run --locked --example evaluate -- sheet /path/to/case/a1d1/timestamps.txt > /path/to/case/a1d1/review.tsv
```

`line`、`time`、`heading` は入力に対応する。入力を更新したら照合をやり直す。残りの列は次のように記入する。

| 列        | 記入内容                                                                                                                                                                                                       |
| --------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `event`   | 意味で対応するイベント ID。単に時刻がずれていても同じ ID。確認済みのどの出来事にも対応しない行は `-`。同じ場面か判断できない行は `?` にして理由を `note` に書く。同じ出来事の 2 行目以降にもその ID を付ける。 |
| `correct` | その行で正しく書けている `names` / `numbers` の欄名。意味が同じ数字表現も含む。                                                                                                                                |
| `wrong`   | 誤った表記・数値の欄名。実際に出た表記は `heading` に残る。                                                                                                                                                    |
| `omitted` | 見出しがその情報に触れていない欄名。                                                                                                                                                                           |
| `note`    | 頭出し、同一性、訂正などの判断根拠。                                                                                                                                                                           |

同じ列に複数の欄名が入る場合は `place|boss` のように `|` でつなぐ。対応するイベントに設定した全欄を 3 種類のいずれかに一度ずつ割り当てる。`event` が `-` または `?` の行では 3 列を空にする。見本のない `holdout` では `original` と `reference_review` を両方省略する。

## 集計

```sh
cargo run --locked --example evaluate -- score /path/to/elliott-part5/case.json > /path/to/elliott-report.json
cargo run --locked --example evaluate -- score /path/to/cases/*/case.json > /path/to/study-report.json
```

`recordings` は録画別の結果で、冒頭の `original_lines` は見本の合計行数。各録画の `reference` に原文の判定、`events` に確認済みの表記・開始許容範囲・根拠、`runs` に各条件の生成結果を保存する。最初の 1 条件から採点できる。残りは `missing_conditions` に出る。

| 項目                            | 数え方                                                                                                                                                                                                                                                                                         |
| ------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `matched` / `missed`            | 確認済みの出来事ごとの対応件数。`missed` には対応を確認できなかったイベント ID が残る。判定保留の行があれば、`uncertain` の理由と合わせて読める。                                                                                                                                              |
| `extra` / `unassessed`          | 未対応行は開始秒が連続調査区間内なら余分な行、区間外なら未調査。見本の最終行以降にも同じ基準を使う。                                                                                                                                                                                           |
| `uncertain`                     | 対応判定を保留した行の件数と理由。調査区間の内外を問わず独立に集計する。                                                                                                                                                                                                                       |
| `duplicates`                    | 同じイベントへの複数の行は、開始許容範囲に最も近い 1 行を代表にする。同距離なら先に出た行を取り、残りを重複として記録する。                                                                                                                                                                    |
| `outside_start_window`          | 代表行の開始秒が許容範囲から外れた件数。`drift_seconds` は早い場合が負、遅い場合が正、範囲内が 0。録画の長さを越えた行は `out_of_recording` にも数える。                                                                                                                                       |
| `wrong_names` / `wrong_numbers` | 対応が確認できた全行で誤った固有名詞・数字の欄数。言及を省いた欄は `omitted` として区別する。                                                                                                                                                                                                  |
| `comparisons`                   | 同一録画で他方の条件を固定した比較。両側で検出した件数 `common`、新規検出 `gained`、検出消失 `lost`、各件数の差を出す。辞書比較の `corrected_count` / `regressed_count` は、両側の代表行で同じイベント・同じ欄の判定が誤→正／正→誤になった件数。新規検出や言及を省いた欄はこの分子に入らない。 |

`surveyed_seconds` と区間リストを数値に添えて報告する。未調査区間の未対応行がある録画では全編を通した誤検出率を確定できない。`holdout` の結果は開発録画と分けて読む。

### 変更前後の検出と頭出しを比べる

同じ録画・調査区間・採点対象で変更前後の `score` を保存し、次のコマンドを実行する。

```sh
cargo run --locked --example evaluate -- compare-revisions before.json after.json > comparison.json
```

各録画について両方にある音声・辞書の条件を照合する。`gained` と `lost` は新しく拾えた出来事と消えた出来事のID、`count_changes` は余分な行や重複を含む件数の増減。両方で拾えた出来事には、各版の代表行が開始許容範囲から何秒早いか（負）・遅いか（正）を `drift_seconds` に記録する。`entered_start_window` と `left_start_window` は、それぞれ範囲内に入ったIDと範囲外になったIDを示す。

## Rust 移行時の照合

[人手の8件と開始範囲](evaluation-issue-26.md)、[変更前の7行](evaluation-issues-32-33.md)、[変更後の8行](evaluation-issue-34.md)から、辞書が空の条件を[テスト用に再構成](../tests/fixtures/evaluation)した。元録画の再解析や当時の全出力の再採点は行っていない。照合対象は公開された時刻と対応判定で、見出しは表から復元した。

```sh
cargo test --locked
cargo run --locked --example evaluate -- score tests/fixtures/evaluation/before.json > before.json
cargo run --locked --example evaluate -- score tests/fixtures/evaluation/after.json > after.json
cargo run --locked --example evaluate -- compare-revisions before.json after.json
```

旧版（`c043559`）と Rust 版で空の照合票の TSV と、両条件の採点・版間比較の JSON の内容が一致した。対応は7件から8件、開始が許容範囲内のものは6件から8件に増えた。第3章再開の遅れは許容範囲より8秒遅い状態から範囲内に入り、第4章の導入が加わった。

`cargo test --locked` は旧評価6件と音声分割2件に加え、上の記録、TSV の引用符、完全無音を挟む微小音、境界をまたぐ重複、FFmpeg で作った遅延音声などを検証する。認識には時刻付きの固定結果を使う。実際の日本語の認識精度は方式決定後に別途測る。

生成結果は下書きとして使い、対象区間の節目、頭出し、内容・名前・数字を元映像と照合します。余分な行、重複、判定保留が残る場合は手直ししてください。過去の評価条件・数値は以下の個別記録を参照してください。

## 関連文書

- [録画別のタイムスタンプ生成結果](evaluation-comparison.md)
- [未使用録画で測る概要欄の手直し](evaluation-issue-26.md)
- [章の再開と導入の頭出し](evaluation-issue-34.md)
- [未使用録画『パラノマサイト FILE38 伊勢人魚物語』での概要欄評価](evaluation-issue-35.md)
- [掲載結果の再評価](evaluation-issue-45.md)
- [概要欄をそのまま掲載できるかの最終確認](evaluation-issue-7.md)
- [依頼の報告を残す選定と、重複・余分な見出しの再評価](evaluation-issues-10-11.md)
- [地名・日付の再読と、音声を加えたときの掲載差](evaluation-issues-12-13.md)
- [閲覧の除外と、拠点到着・依頼受注の掲載結果](evaluation-issues-22-23.md)
- [アイテム入手と依頼完了の頭出し](evaluation-issues-24-25.md)
- [章やフェーズを見返すための概要欄の評価](evaluation-issues-32-33.md)
- [更新通知と場所の再訪の評価](evaluation-issues-40-41.md)
- [シナリオ開始と素潜り漁の評価](evaluation-issues-42-43.md)
- [物語の切り替わりと遅れて表示される到着カードの評価](evaluation-issues-44-66.md)
- [依頼の取りこぼしと会話の頭出しの再評価](evaluation-issues-8-9.md)
- [実録画による評価](evaluation-results.md)
