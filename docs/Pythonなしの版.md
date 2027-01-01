# Python なしの版(ブランチ `rust-only`)

既定のブランチの版(4.10.10 から、ふだんは exe の中だけで動き、設定で Python に戻せる)から、
**Python のファイルと、Python に戻す仕組みを取り除いた**版です。画面・計算・帳票・印刷の位置・保存先・DB の形・
`app_id` は変えていません。

## 前の版との違い

| 何が | 前の版(既定のブランチ) | この版 |
|---|---|---|
| PC に要るもの | Python・Flask・waitress(戻したときに使う) | なし |
| `data\rust_off.txt`・`config/app.json` の `rust_off` | 書くと Python に戻る | **読まない**(戻すときは前の版のフォルダを使う) |
| Access から「表を持ってくる」 | Python の変換ツール(pyodbc か、同梱の予備) | `cscript` → ADODB → ACE。**Access か ACE が無い PC では読めない**(理由を言って断る。表は変わらない) |
| 設定「変換ツールのフォルダ」(`converter_dir`) | 読む | 読まない(設定の値は消さない) |
| コマンドの道具(`scripts\*.py`) | 取り込み・重複の数えなど | なし。重複の片付けは設定画面の「--fix を実行」 |

## 入れ替え方・戻し方(利用者が決めてから)

1. 前の版を終わらせる(終了ボタン。残っていれば、この版が起動のときに止めてよいか確かめて止める)
2. この版の「資材ツール」フォルダを置いて `梱包資材総合ツール.exe` を起動する。手元のデータ
   (`%LOCALAPPDATA%\PackagingTool`)は同じ場所・同じ形なので、そのまま使える。まだ送れていない発注も、つながれば送る
3. 戻すときは、この版を終わらせて前の版のフォルダから起動する(データはそのまま)

先に試すだけなら、`PackagingTool-NoPython-trial` の `試しに起動.bat`(設定とデータは写しを使い、共有に書かない)。

## 作り

```
src-tauri/src      窓(Tauri)
src-tauri/core     入口の引数・1台で1つの錠・連携契約 v1・ブラウザ版の待ち受け・要求の振り分け
src-tauri/app      画面(状態・権限・テンプレートの組み立て)
src-tauri/biz      業務の処理(取り込み・選定・配置・送信・帳票)。data/ は固定の表と schema.sql
app/templates・app/static   画面の HTML・CSS・JS・字形
config/            app.json(固有値)・places.json(共有の置き場所の既定)・test_lots.json
```

`src-tauri` の中の「元: packaging_tool/〇〇.py」は、既定のブランチにある移す前の Python の名前です。
業務の直しは両方のブランチに入れます(`src-tauri/biz`・`src-tauri/app`・`app/` は両方で同じ)。

## 作り方・試験

GitHub Actions(`.github/workflows/no-python-windows.yml`)が push のたびに作って確かめます。

- 作る: `cargo test`、exe、配る zip(`scripts/make_dist.ps1`)、試しの一式(`tools/make_trial.ps1`)。zip は `scripts/check_dist.ps1` が
  リポジトリと1ファイルずつ比べ、欠けても余っても失敗にする
- **Python を消した Windows** に zip だけを置いて確かめる: 窓の起動と停止・ブラウザ版の全画面と操作・連携契約 v1・メモの控え・試しの一式・
  Access の読み取り(ACE を入れて、Python が読んだ答えと照合)・前の版(4.9.10 を本当に動かして作ったデータ)の引き継ぎ(`tests/windows/*.mjs`)
- 計算が前の版と同じかは、見本(`src-tauri/biz/tests/golden`。既定のブランチの Python が作ったもの)と照合する

版を上げる: `powershell -ExecutionPolicy Bypass -File tools\bump.ps1 4.10.11 "見出し" 本文.txt`
