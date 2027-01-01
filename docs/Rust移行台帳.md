# Rust 移行台帳(第2段)

最終目標は、梱包資材総合ツールを全部 Rust にして、ラインPC の Python・Flask の有無に左右されなくすることです。
**修正の依頼を待たずに、全部の業務機能を下の「4. 順番」のとおりに Rust へ切り替えます**(VER4.10.x から)。
作りと決まりは Coil-tools の `docs/Rust移行台帳.md` とそろえてあります。切り替える前の先頭はブランチ `before-switch` に残してあります。

## 1. 切り替えの決まり

1. 振り分け(`src-tauri/core/src/router.rs`)は「Rust にある道は Rust、無ければ Python へ中継」。窓とブラウザ版で同じ
2. **作業状態の持ち主を2つにしない。** 下の表の「区切り」は、同じ状態(メモリの作業状態・手元DB の表・共有DB)を読み書きする道を
   まとめたもの。区切りの中は一度に切り替える
3. **順番は「4. 順番」で決定。** 修正の依頼を待たない。途中で修正の依頼が来たら、それを先に行う。直しと切り替えは別のコミットにする
4. 作り終えた土台(土1〜土6)は作り直さず、使う区切りで画面につなぐ
5. 1つの区切りの進め方:
   1. いまの Python の答えを**見本**として固める(応答の本文・手元DB・CSV・帳票の HTML)
   2. Rust に移し、画面につなぐ
   3. 見本との比べ・画面の操作・連携契約の試験を Windows の Actions で通す
   4. この台帳に結果を書き、版を上げて push する
   5. 合格したら確認を待たずに次の区切りへ。落ちたら直してから進む
6. **Python と答えが違ったら、見本や試験のほうを都合よく変えない。** 原因を調べ、Python の側の誤りと思うときも、いまの動きに合わせたうえで
   この台帳の「Python の誤りと思うもの」に書く
7. **切り替えた区切りは、設定で Python の処理に戻せる**(区切りごと)。Python の側の処理は、利用者が現場で使って問題が無いと言うまで残す
   (「1版だけ残して次の版で消す」はやめた)
8. 画面・計算の結果・帳票・印刷の位置・保存先・DB の形・app_id は変えない。既存の機能を削らず、既存のデータを消さない。
   Access は cscript → VBScript → ADODB → ACE のまま(Rust から同じ `.vbs` を起こす)。ラインPC に追加の部品を求めない
9. **別の PC で現場と資材が同時に動くときの、共有DBへの書き込みの守り**は土6 の1か所に置き、切り替えた区切りも同じものを使う。
   共有DB へ書く区切りは、試験用の DB で「途中で通信が切れる」「同じ物を2回送る」「2台が同時に書く」を Python 版と並べて確かめる
10. 共有DB と実データを試験で書き換えない。パスワードの値や作業者名を、コード・文書・ログ・試験に書かない
11. 現場の版の入れ替えは行わない(利用者が決める)
12. 止まって聞くのは、仕様を変えないと進めないとき・既存のデータの形を変える必要があるとき・残りが現場の結果待ちと Python を取り除く作業
    (終3)だけになったとき。それ以外は自分で決めて、理由をこの台帳に書いて進める。実機でしか確かめられないことは「実機待ち」に書いて進める

13. **(2027-01-01 の方針)現場での入れ替え試験を待たない。** 「実機待ち」はこの台帳に書くだけにして次へ進む。全部の機能を切り替えたら、
    Python を取り除いた版を別のブランチ `rust-only` に作る(既定ブランチには入れない。入れるのは利用者が現場で試して返事をしたあと)。
    既定ブランチは Python に戻せる形のまま。両方の版の zip を Actions で作り、中身が欠けたら失敗にする。あとの直しは両方に入れる
14. リポジトリは公開。作業者名・納入先・パスワードの値などを書かない。落ちた試験を残して次へ進まない(continue-on-error で隠れた失敗も直す)

## 2. いまの大きさ(VER4.10.0。試験を除く .py の行数)

| まとまり | 行数 | 主なもの |
|---|---|---|
| 業務の処理(`packaging_tool/`) | 約 49,300 | 選定・配置・取り込み・書き戻し・倉庫連携・権限・管理者以外停止 |
| 画面の道(`app/`) | 約 15,000 | 16 の Blueprint(ルート)・画面の組み立て |
| 試験(`tests/`) | 160 ファイル・約 4,600 件 | VBA の結果との照合・見本・画面の流れ |

画面の JS・CSS・テンプレートの見た目は移しません(HTML を組み立てる側だけが Rust になる)。

## 3. 区切り(切り替える単位)

「重さ」は 小・中・大。「見本」は、同じ結果かを確かめるために今あるもの。

### 済んでいるもの(第1段。VER4.10.0)

| 番号 | 中身 | いまの場所 |
|---|---|---|
| 済1 | 窓・帳票の窓・起動・2つ目の判断・`--status`・`--stop`・通知(連携契約 v1) | `src-tauri/src/` `src-tauri/core/` |
| 済2 | ブラウザ版の待ち受け・Host・Origin・Sec-Fetch-Site の確認・合言葉の付け足し | `web.rs` `router.rs` |
| 済3 | メモの未送信の変更の控え(書く・読む・ブラウザからの移し) | `memo.rs` |

### 土台(どの機能より先に要る)

| 番号 | 中身 | 道 | Python の元 | 状態の持ち主 | 見本 | 重さ |
|---|---|---|---|---|---|---|
| 土1 | 数の丸め・文字の扱い(VBA の決まり) | なし(部品) | `vba_compat.py` ほか | なし | `test_no_truncation` `test_board_selection_algorithm`(VBA の丸め) | 小 |
| 土2 | 取り込み元の読み方(第1・第2パス・3回見る・写してから読む) | なし(部品) | `source_db.py` `sync_sources.py` `lot_first_failures.py` | `%TEMP%` の写し | `test_source_db*` `test_lot_second_dir` `test_unreadable` | 中 |
| 土3 | 手元DB の開き方・壊れたときの戻し方・表の形 | なし(部品) | `db.py` `master_schema.py` | 手元DB | `test_db*` `test_pattern_sync` | 中 |
| 土4 | ログ・操作の記録・エラーの記録 | `/log` `/api/log/*` `/api/trace/*` `/api/client-error` | `logging_utils.py` `trace_log.py` `user_log.py` | ログのファイル | `test_log*` `test_trace*` `test_freeze_guard` | 中 |
| 土5 | 設定・配布設定・管理パスワードの照合・権限(値は文書・コードに書かない) | なし(部品) | `user_settings.py` `distribution.py` `access_control.py` `auth_state.py` | 設定 JSON・共有のマスタ | `test_settings*` `test_access*` `test_auth_state` | 中 |
| 土6 | **共有DBへの書き込みの守り**(送り直し・重複の除き・書き込みの錠) | なし(部品) | `outbox_sync.py` `sync_writeback.py` `dedupe.py` | 手元DB の送り箱・共有DB | `test_outbox*` `test_data_sync` `test_dedupe*` `test_board_usage_shared` | 大 |

**土1〜土6 は Rust に移しました(`src-tauri/biz`。画面にはつないでいない・現場の動きは変わらない)。** Python の答えを見本
(`src-tauri/biz/tests/golden/`。`tools/rust_golden.py` で作る・`--check` で古くないか見る)にして、同じ入力で全件同じことを試験で確かめています。

| 番号 | Rust | 見本 | Python と違うところ(わざと) |
|---|---|---|---|
| 土1 | `cp932.rs` `import_values.rs` | `土1_読み替え.json` | なし |
| 土2 | `source_db.rs` `sync_sources.rs` `lot_first_failures.rs` | `土2_取り込み元.json` `土2_選び方.json` | 読めない写しの救い出し(`_rescue_copy`)は移していない |
| 土3 | `local_db.rs` `sqlite_toolkit.rs` | `土3_手元DB.json` `土3_読み書き.json` | 共有のマスタの形(`master_schema.py`)は共有DB に書くので業1 へ回す |
| 土4 | `logs.rs` `log.rs` | `土4_ログ.json` | なし |
| 土5 | `settings.rs` `distribution.rs` `access.rs` | `土5_設定.json` | 管理パスワードの初期値はコードに書かず、呼ぶ側が渡す |
| 土6 | `writeback.rs`(+試験用 `pt-writeback`) | `土6_書き戻し.json` と `tools/writeback_check.py` | 実績(`pattern_sync`)の送信と、重複の掃除(`dedupe.py`)は業8 で移す |

土6 の送る動きは、**試験用の共有DB(一時フォルダに作る)だけ**で、Python 版と Rust 版を並べて確かめます(`tools/writeback_check.py`。
Windows Actions でも毎回流す)。送ったあとの共有DB と手元の同期記録が1文字も違わないこと:

- ふつうに送る(発注・入出庫で在庫を増減・コメント・ボード使用実績・確認済み・取り消し・外した印)
- 途中で通信が切れる(送ったあと手元に「済」と書く前に落ちる → 10分後に同じ送信ID で送り直す → 二重にならない。共有が見えない間は送らずに理由だけ)
- 同じ物を2回送る(続けて2回・手元の記録が欠けて全部送り直し・2台が同じ発注キーを持つ)
- 2台が同時に書く(Python 同士・Rust 同士・Python と Rust。全部が1回ずつ届く・番号が重ならない・在庫が両方の分だけ増える)

**実機待ち:** 本物の共有フォルダ(ネットワーク越しの錠の効き方)と、本当に線を抜いたときの動き。

**Windows では見本と比べない場面(見本は Linux で作るため):** 置き場所の区切り(`\` と `/`)はそろえて比べる。1バイトだけのファイルの開き方(Linux の Python は開け、Windows の Rust は断る。Windows の Python の答えは実機待ち)と、ファイル名の大文字・小文字(Windows は区別しない)は比べない。

### 業務の区切り

| 番号 | 中身 | 道 | Python の元 | 状態の持ち主 | 見本 | 重さ |
|---|---|---|---|---|---|---|
| 業1 | マスタを見る・直す(マスタ管理) | `/api/master/*` | `master_admin.py` `master_common.py` | 共有のマスタ | `test_master*` | 中 |
| 業2 | 取り込み(起動時・手で・記録) | `/api/settings/import*` `/report/import-diag` | `sync_import.py` `import_specs.py` `data_sync.py` `import_diag.py` | 手元DB の台帳・マスタの表 | `test_import*` `test_sync*` | 大 |
| 業3 | Lot 一覧・予定ロット・Lot 印刷 | `/lot` `/api/lot/*` `/report/<name>`(Lot) | `lot_service.py` `lot_query.py` `lot_plans.py` `reports.py` `printing.py` | 手元DB・共有の予定 | `test_web_lot*` `test_lot*` `test_report*` `test_print*` | 大 |
| 業4 | 資材選択(パレット・ふた・板・角材・特例) | `/selection` `/api/selection/*` | `selection_session.py` `pallet_service.py` `board_selection_*.py` `special_packaging.py` `fit_setting.py` | **メモリの作業状態**と手元DB | **VBA との照合の試験**・`test_web_selection` `test_selection*` `test_board*` | 大 |
| 業5 | 配置(配置図・自動配置・印刷) | `/layout` `/api/layout/*` | `layout_session.py` `placement_*.py` `tiling_algorithm.py` | **メモリの作業状態**(保存していない図) | `test_web_layout` `test_placement_*` `test_tiling*` `test_unsaved_maps` | 大 |
| 業6 | パレット選定の別枠 | `/pallet-fit` `/api/pallet-fit/*` | `pallet_threshold.py` `pallet_list.py` | 手元DB | `test_web_pallet_fit` | 中 |
| 業7 | 簡易在庫・保管位置マップ | `/inventory` `/api/inventory/*` | `location_service.py` `pallet_map_session.py` `map_data.py` | **メモリの作業状態**(保存していない図)・共有 | `test_web_inventory` `test_location*` `test_pallet_map` `test_map_*` | 中 |
| 業8 | 倉庫連携(発注・受払・切断依頼・コメント) | `/warehouse` `/api/warehouse/*` `/report/cut-sent/*` | `warehouse_service.py` `cut_requests.py` `work_context.py` | 手元DB の送り箱・共有DB | `test_web_warehouse` `test_warehouse*` `test_cut*` | 大 |
| 業9 | 包装仕様書 | `/api/spec-sheet/*` | `spec_sheet.py` | 共有の画像 | `test_spec_sheet*` | 小 |
| 業10 | メモ(シート・印刷) | `/memo` `/api/memo/*`(控えは済3) | `memo_store.py` | 手元DB | `test_memo*` | 小 |
| 業11 | 作業済みの印(日報) | なし(取り込みの中) | `nippou_done.py` | all-tools の日報DB | `test_nippou_done` | 小 |
| 業12 | 表を持ってくる(Access の変換) | `/api/settings/table-bring*` | `table_bring.py`(`.vbs` はそのまま) | 一時ファイル | `test_bundled_access_reader` `test_converter_children` `test_table_*` | 中 |

### 最後に残るもの(画面の組み立てと起動の中身)

| 番号 | 中身 | 道 | Python の元 | 重さ |
|---|---|---|---|---|
| 終1 | 管理者以外停止・止めてよいかの判定・自動終了 | `/api/control/stop` `/api/alive` `/api/shutdown` | `remote_stop.py` `stop_keep.py` `control_state.py` `idle_exit.py` | 中 |
| 終2 | 画面の組み立て(テンプレート)・設定画面・待機画面・モードの切替 | `/settings` `/` `/api/mode` `/api/health` | `app/` `boot_server.py` `boot_screen.py` `shell.py` | 大 |
| 終3 | Python をやめる(bridge.py・start_app.py・launch_guard.py・process_manager.py を消す) | なし | 起動まわり | 中 |

## 4. 順番(決定)

0. **起動の直し**: デスクトップ版が準備の終わる前に ready を出す問題(ready のあとの `--status` はすぐ 0)
1. **土1・土3・土4**(済。部品だけ)
2. **業10・業9・業11**(小さく、状態の持ち主が手元DB だけ)で、切り替えの手順(見本・Python へ戻す設定)を固める
3. **土6**(済)を使って **業8・業2**
4. **業3・業6・業1**
5. **業4・業5・業7**(メモリの作業状態を持つもの。区切りの中を一度に)
6. **土2・土5**(済)をつなぎ、**業12・終1・終2**
7. **終3**(Python を取り除く)は、利用者の返事のあと

## 4-2. 進み

| 区切り | 版 | 結果 |
|---|---|---|
| 0 起動の直し | 4.10.1 | 状態ファイルを書けるまで ready を出さない。`tools/ready_status_check.ps1`(読まれている最中に3回起動)を Windows Actions で。**Windows 合格(3回とも 0)**。直す前の版で落ちることは Actions では示せていない(試験を足した最初の版は、試験の書き方の誤りで確かめられなかった) |
| 業10 メモ | 4.10.2 | `/api/memo/sheets*` を Rust(`pt_biz::memo_store`)。見本 51 件(`業10_メモ.json`)・同じ exe で Python に戻したときと 51 件同じ(`tools/part_compare.py`)・メモの控え3場面・8画面の押し確かめ。Windows: 並べる試験が CI で3回 NG だったのに、手順が最後の命令しか見ず緑になっていた(2027-01-01 に見つけて訂正)。違いは「消したメモの一覧」の並び(消した**秒**の順)だけで、両側を Python にしても同じ所が違う=試験の並べ方の穴と確かめた。4.10.5 で別の秒に消すように直し、途中の NG でも手順を止める。**直した版の Windows の結果待ち**。画面(`/memo`・`/memo/print`)の組み立ては終2 まで Python(読むだけ) |
| 業9 包装仕様書 | 4.10.3 | `/api/spec-sheet/*` を Rust(`pt_biz::spec_sheet`・取り方は `pyurl` で urllib と同じ)。ロット検索からの取り始めは Python が外枠に頼む(`spec_prefetch`。取っている最中・失敗の覚えは Rust の1か所)。見本 28 件(試験用の閲覧システム: 正常・PDF・404・401・403・500・図面でない・大きすぎる・転送・転送の輪・種類なし・分割送り・つながらない・名前が引けない・ftp)・同じ exe で Python に戻したときと 22 件同じ(つながらない・名前が引けないの文言は OS が書くので、Windows では見本と比べず、同じ PC の Python 版と並べる)。**Windows 合格**(並べて見つけた違い: Windows の接続できない理由の文の最後の「.」を Python は落とす → 合わせた)。**実機待ち**: 社内の閲覧システム(https の証明書・プロキシ・TLS の失敗の文言は OS の TLS の文になる) |
| 業8 倉庫連携 | 4.10.4 | 一覧・取り込み直し・同じロット・CSV・コメント・取消・確認・外す・切断依頼を Rust(`pt_biz::warehouse_api` ほか)。**共有への書き戻し(9表・実績・守りの用意)は外枠の1か所**: Python の残りの処理は `shell_events.ask("write_back")` で頼んで待つ。送信・切断依頼を送るは、確かめまで Python(資材選択の作業状態を読むため。業4 で移す)・表に書くのは外枠(`ask("orders")`・`ask("cut_send")`)。見本: コメント26・発注ほか約450の操作の列、試験用の共有DB で Python 版と 37 項目(2台同時・通信切れ・2回送る)、同じ exe で Python に戻したときと 63 の要求・手元DB・共有DB・CSV が同じ。紙面の組み立て(`/report/cut-sent/*`)と予定ロットは業3 |
| 業2 取り込み | 4.10.5 | 手元の表を書き換える所を Rust(`pt_biz::imports`): マスタの総入れ替え(36表)・仕掛台帳(1つ目/2つ目の置き場所・3回続いたときだけ2つ目・BOX の候補)・実績(変わったものだけ)・診断の記録。前後の段取り(いつ読むか・探す・画面の進み具合・取り込んだ印)は Python に残し、`ask` で頼んで待つ。**仕掛台帳は共有の上で直接開かない**決まりの置き場所も渡す(渡らなければ取り込まない)。見本 31 場面・同じ exe で Python に戻したときと 18 の要求・手元DB 全表・記録 1,350 行が同じ。残り: 発火条件の表を共有に作る・ID を埋める=業1、適合範囲の再計算=業6、テストロットの入れ直し・重複の掃除(`--fix`)=終2 の前に |
| 業3 予定ロット + 業11 日報 | 4.10.6 | **予定ロットの表に書く所ぜんぶ**(入れる・外す・作業済み・確認・まだ送っていない行を残す取り込み)と、日報から作業済みにする突き合わせを Rust(`pt_biz::lot_plans`・`nippou`)。Python は `ask` で頼む。業11 は業3 も Rust のときだけ(書き手を2つにしない)。見本 320 場面(でたらめな操作の列)・同じ exe で Python に戻したときと 39 の要求・手元DB・共有DB が同じ。**業3 の残り(まだ Python)**: Lot 一覧・検索・ロット情報・予定を開く手順・印刷。どれも読むだけで、画面の組み立てと一緒に移す |
| 業6 パレット適合設定 | 4.10.7 | **探す・見本・製品で確かめる・共有への反映・元に戻す・変更の記録**と、適合範囲の計算し直し(取り込みのあとにも走る)を Rust(`pt_biz::fit_setting`・`pallet_fit`)。見本の覚えも外枠が持つ。確かめ(資材モード・管理者認証)・置き場所・反映のあとの取り込み直しの段取りは Python に残し、`ask` で頼む。見本: 適合範囲 70 場面 822 行・適合設定 50 場面 1,736 手(共有の2ファイルを1手ごとに全部の行で比べる。見本のあとにほかが直した・閾値マスタが途中で切れた・2回送った・元に戻すを2回 を含む)・2台が同時に反映しても書けるのは1台だけ。同じ exe で Python に戻したときと 35 の要求・手元DB・共有の全部の表が同じ(Linux。Windows の結果はこれから。**実機待ち**) |

**Windows の結果(2027-01-01 05:35 まで)**: 業10・業9 は、両方の枝の 56bb0d7・3b90cfd で全部同じ(4回とも)。**業8・業2 は 3b90cfd では同じだが、56bb0d7 では1回ずつ NG。業3・業11 は 3b90cfd の2回とも NG**。
業3 の NG は試験の側の2つの穴: 共有の番号を外すつもりで別の列を外していた・共有が見えない間に書いた行が送られる時期を待っていなかった(送り直しは画面の心拍が起こすのに、試験は心拍を送っていなかった)。
業8・業2 の NG も、裏の仕事と次の要求の順で変わる所と見ている(**推測**。業8 は下の 4-3 の誤りで同じ形になる)。並べる試験は、要求のたびに裏の仕事が止まるのを待ち、待ちきれなければ落ちるようにした。
そのぶん、裏の仕事と重なったときの動きはこの試験では見ない(2台同時・途中で切れる・2回送る は `biz/tests/writeback.rs`)。直した後の Windows の結果はまだ。

### 切り替えの仕組み(業10 で作った。どの区切りも同じものを使う)

- **Python に戻す**: `<ローカル領域>\data\rust_off.txt` に区切りの番号を1行ずつ(`全部` で全部)。次の要求から効く。
  配る一式で戻すときは `config/app.json` の `"rust_off": ["業10"]`(起動のときに読む)
- **確かめの持ち主は Python の1か所**: Rust が答える前に、同じ要求に `X-Rust-Gate: 1` を付けて Python に送り、
  合言葉・譲ったタブ・現場の画面の権限・モードの追従・操作の記録を通す(`app/__init__.py` の `_register_rust_gate`。通れば 204)。
  断られたら、その答えをそのまま返す。外から来た `X-Rust-Gate` は外枠が消す。終1・終2 で確かめを Rust に移すまでこの形
- 答えの本文は Flask の `jsonify` と同じ書き方(鍵の並べ替え・ASCII だけ・最後に改行)。頭(nosniff・no-store など)も同じ
- Python と同じにできない入力(本文が JSON の物でも空でもない値・`<int:…>` に合わない番号・HEAD など)は Python にそのまま渡す。
  画面はそういう要求を送らない
- Python が落ちているときは、確かめを通せないので Rust も答えない(前と同じ「Python の処理が動いていません」)

### Python と違うところ(わざと・同じにできない)

- 業9: TLS(https)で失敗したときの理由の文は、Python は OpenSSL の文、Rust は OS(Windows は schannel)の文。送る User-Agent は `Python-urllib/3.12` に固定
  (Python は動いている版の番号)。プロキシの除外は、名前を引き直した別名(`getfqdn`)では見ない

### 業8 の分け方(決まり 2 を守るため。2026-12-31 に道21本を調べて決めた)

業8 の道には、ほかの区切りの持ち物に触るものがある。持ち主を2つにしないため、次のように分ける:

| 分け | 道 | 持ち物 | いつ |
|---|---|---|---|
| 8a | コメント(`/api/warehouse/comments*`・`/comment`)・取消(`/cancel`)・確認(`/confirm`・`/unconfirm`)・切断依頼(`/api/cut-requests*`・`/report/cut-sent/*`)・書き出し(`/export`)・一覧(`/orders`・`/refresh`)・同じロット(`/same-lot`)・在庫の下書き(`/stock/plan`・`/drafts/discard`) | 倉庫発注・発注コメント・切断依頼(手元DB の送り箱) | 業8 の版 |
| 8b | 送信(`/api/warehouse/send`) | 倉庫発注に書くが、**資材選択の作業状態(業4・メモリ)を読む** | 業8 の版。選択の中身は Python に「読むだけ」で頼む(業4 を移すまで) |
| → 業3 | 予定ロット(`/api/warehouse/lot-plan*`) | 予定ロットの表(業3 の持ち物) | 業3 の版(業11 と一緒) |

**共有DB への送り(書き戻し)は、業8 の版から外枠(土6 の `writeback.rs`)の1か所にする。** Python の残りの処理が送るとき
(`sync_writeback._write_back`)は、外枠に頼んで終わりを待つ(`shell_events.ask`)。取り込み(業2)は `BEGIN IMMEDIATE` の中で未送信を
確かめてから入れ替えるので、別のプロセスが書いても消さない → 業8 を先に、業2 を次の版でつなぐ。Python に戻す設定のときは Python が送る。
同じ PC の中で2つが同時に送っても、手元の同期記録の予約(`BEGIN IMMEDIATE`)で同じ行は1度しか拾わない(土6 で確かめた形)

## 4-3. Python の誤りと思うもの(いまの動きに合わせてある)

- **「確認を外す」「確認」が、手元でだけ元に戻って見えることがある**(再現済み。Python 版から元々ある)。取り込みは、共有を読んでから手元の錠を取る。そのあいだに確認を外して共有へ送り終わると、
  古い中身で手元を入れ替える。共有は正しい。取り込みの終わりに「いまの共有の姿で読んだ」と覚えるので、共有が次に変わるか「更新」を押すまで直らない。直すなら、読む前の姿を覚え、錠を取った後に姿が変わっていたら読み直す。**動きが変わるので、まだ直していない**。
- **パレット適合設定で、2台が同じ「表に足す」を同時に反映すると、同じ行が2つ入る**(再現済み。Python 版から元々ある)。直す・消す行は書く直前に見本のときと同じかを確かめるが、足す行は「もう誰かが足したか」を見ていない。
  起きるのは、列に決まり(重複の禁止)の無い表 = Access から変換した現場の形のとき。2つとも同じ中身なので範囲の計算は変わらない。片方を「元に戻す」で消せる。直すなら、足す前に同じ鍵の行が無いかを同じ取引の中で見る。**まだ直していない**。

## 5. 実機で見ること(区切りごと)

- 見本との1文字ずつの照合は試験で。帳票の印刷の位置は、ライン PC のプリンタで1枚刷って前の版と重ねる
- 共有DB へ書く区切り(土6・業2・業8)は、別の PC で現場と資材を同時に動かして、書き込みがぶつからないこと
