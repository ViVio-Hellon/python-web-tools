#!/usr/bin/env python3
"""Rust へ移した区切りを、本物の入口(同じ exe)で Python に戻したときと並べる(配らない・試験用)

    python tools/part_compare.py --exe src-tauri/target/release/PackagingTool.exe --part 業10

同じ置き場所の写しを2つ作り、片方は Rust で答え、片方は `data/rust_off.txt` で Python に戻して、
同じ要求を同じ順に流す。答え(状態番号・本文)と、終わったあとの手元DB が同じかを見る。
日時は動くので `YYYY-MM-DD HH:MM:SS` の形をそろえてから比べる。
ブラウザ版の入口(127.0.0.1)へ、画面と同じ頭(Origin・Sec-Fetch-Site)で送る。
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))
sys.path.insert(0, str(ROOT))
from memo_loss_check import python_pids, start  # noqa: E402

STAMP = re.compile(r"\d{4}[-/]\d{2}[-/]\d{2}[ T]\d{2}:\d{2}:\d{2}")


def steps_for(part: str) -> list[tuple[str, str, str | None, str | None]]:
    if part == "業10":
        import rust_golden
        # 日時を進められないので、30日たって消える場面は除く(見本との照合で確かめている)
        return [(m, p, b, c) for (m, p, b, c, _now) in rust_golden.MEMO_STEPS]
    if part == "業9":
        nos = [f"P{n:03d}" for n in range(1, 13)]
        out = [("GET", "/api/spec-sheet/x-y", None, None), ("GET", "/api/spec-sheet/P001/image", None, None)]
        out += [("WAIT", f"/api/spec-sheet/{no}", None, None) for no in nos]
        out += [("GET", f"/api/spec-sheet/{no}/image", None, None) for no in ("P001", "P002", "P003", "P012")]
        out += [("POST", "/api/spec-sheet/P003/refresh", None, None), ("WAIT", "/api/spec-sheet/P003", None, None)]
        # つながらない・名前が引けない(理由の文は OS が書くので、同じ PC の上で Python と並べる)
        out += [("SET", "refused", None, None), ("WAIT", "/api/spec-sheet/R001", None, None),
                ("SET", "dns", None, None), ("WAIT", "/api/spec-sheet/D001", None, None)]
        return out
    if part == "業8":
        return steps_warehouse()
    if part == "業2":
        return steps_import()
    if part == "業3":
        return steps_plans()
    if part == "業6":
        return steps_fit()
    if part == "業1":
        return steps_master()
    raise SystemExit(f"知らない区切り: {part}")


# ------------------------------------------------------------------ 業8 倉庫連携(試験用の共有DB つき)
def make_share(folder: Path) -> Path:
    """試験用の共有マスタ(一時フォルダ)。発注1件・切断依頼2件・在庫・権限。"""
    import writeback_check as wb
    folder.mkdir()
    path = folder / "梱包資材マスタ.sqlite3"
    wb.make_shared(path)
    conn = sqlite3.connect(str(path))
    from packaging_tool import sync_writeback
    for table in ("切断依頼", "切断依頼状態", "発注コメント"):
        conn.execute(sync_writeback.SHARED_TABLE_DDL[table])
    paper = json.dumps({"title": "切断依頼書", "sheets": ["<p>紙面</p>"], "setup": {"paper": "A4", "margin_mm": 6.0}}, ensure_ascii=False)
    conn.executemany("INSERT INTO 切断依頼 (依頼ID, LotNo, 要約, 送った端末, 送った日時, 題名, 紙面) VALUES (?, ?, '要約', 'PC9', ?, '切断依頼書', ?)",
                     [("cut1", "L1", "2026-12-01 08:00:00", paper), ("cut2", "L2", "2026-12-02 08:00:00", paper), ("cut3", "L3", "2026-12-03 08:00:00", paper)])
    conn.execute('CREATE TABLE アクセス権限 ("ログインID", "PC名", "権限", "有効", "備考")')
    from packaging_tool import access_control
    for code in ("mode:field", "mode:material", "Administrator"):
        conn.execute("INSERT INTO アクセス権限 VALUES ('', ?, ?, 1, '')", (access_control.current_identity().pc_name, code))
    conn.commit()
    conn.close()
    return path


def share_of(local: Path) -> Path:
    return local / "share" / "梱包資材マスタ.sqlite3"


def other_pc(*sqls: str):
    """ほかの端末が共有に書いた。"""
    def work(local: Path) -> None:
        conn = sqlite3.connect(str(share_of(local)), timeout=30)
        for s in sqls:
            conn.execute(s)
        conn.commit()
        conn.close()
        time.sleep(0.05)
    return work


URLS: dict = {}                                     # 置き場所 → 動いている本体(心拍を送る先)


def settle(local: Path, *, sent: bool = True) -> None:
    """裏の仕事(送り・取り込み直し)が止まるまで待つ。`sent` なら、手元の未送信が無くなるまで。

    止まった = 送信中の行が無い・手元のDB も共有のファイルも 0.4 秒動かない。待ちきれなければ**落とす**
    (黙って先へ進むと、裏の仕事の順で結果が変わる)。送り直しは画面の心拍が起こす(30 秒に1回まで)ので、
    画面の代わりに心拍を送りながら、それより長く待つ。
    """
    from packaging_tool import outbox_sync, sync_writeback
    end, last, since, beat = time.time() + 75, None, time.time(), time.time() + 1
    conn = sqlite3.connect(str(local / "data" / "packaging_tool.db"), timeout=30)
    conn.row_factory = sqlite3.Row
    try:
        while True:
            left = conn.execute(f"SELECT COUNT(*) FROM sqlite_master WHERE name = '{outbox_sync.SYNC_LOG_TABLE}'").fetchone()[0] \
                and conn.execute(f"SELECT COUNT(*) FROM {outbox_sync.SYNC_LOG_TABLE} WHERE 状態 = ?", (outbox_sync.SYNC_SENDING,)).fetchone()[0]
            if sent:
                left += sum(outbox_sync.unsent_tables(conn, sync_writeback.WRITEBACK_SPECS, ensure=False).values()) \
                    + sum(outbox_sync.unpushed_mark_tables(conn, sync_writeback.WRITEBACK_SPECS).values())
            share = share_of(local)
            at = share.stat() if share.exists() else None
            now = (conn.execute("PRAGMA data_version").fetchone()[0], at and (at.st_size, at.st_mtime_ns))
            if left or now != last:
                last, since = now, time.time()
            elif time.time() - since >= 0.4:
                return
            if time.time() > end:
                raise RuntimeError(f"裏の仕事が止まりません(残り {left})")
            if sent and left and time.time() > beat:
                send(URLS[local], "GET", "/api/health?beat=1", None, None)
                beat = time.time() + 2
            time.sleep(0.05)
    finally:
        conn.close()


def hide(local: Path) -> None:
    (local / "share").rename(local / "share_見えない")


def show(local: Path) -> None:
    (local / "share_見えない").rename(local / "share")


def numbers(text: str | None, local: Path) -> str | None:
    """`@ロット@`・`@ロット/品名@` を、いまの手元の管理番号に(取り込みのたびに振り直されるため)。"""
    if not text or "@" not in text:
        return text
    conn = sqlite3.connect(str(local / "data" / "packaging_tool.db"), timeout=30)
    try:
        def one(m):
            if m.group(1).startswith(("P:", "P0:")):      # 予定ロットの予定ID(いちばん新しい行・最初の行)
                kind, lot = m.group(1).split(":")
                row = conn.execute(f"SELECT 予定ID FROM 予定ロット WHERE LotNo = ? ORDER BY (共有番号 IS NULL) {'DESC' if kind == 'P' else ''}, 共有番号 {'DESC' if kind == 'P' else ''}, 管理番号 {'DESC' if kind == 'P' else ''}", (lot,)).fetchone()
                return row[0] if row else "nai"
            lot, _, name = m.group(1).partition("/")
            row = conn.execute("SELECT MIN(管理番号) FROM 資材パレット注文管理 WHERE LotNo = ? AND (? = '' OR 品名 = ?)", (lot, name, name)).fetchone()
            return str(row[0] or 99)
        return re.sub(r'"?@([^@"]+)@"?', one, text)
    finally:
        conn.close()


def steps_warehouse() -> list:
    js = "application/json"
    order = {"lot_no": "L1", "hinmei": "木製パレット 1100x1100", "hatchu_code": "C1", "tani": "台", "atu": "1.5", "haba": "1100", "take": "1100", "hatchu_suu": "2"}

    def post(path, **body):
        return ("POST", path, json.dumps(body, ensure_ascii=False), js)

    def get(path):
        return ("GET", path, None, None)
    wh = "/api/warehouse"
    out = [
        get(f"{wh}/orders"), ("POST", f"{wh}/refresh", None, None), post("/api/mode", mode="field"), get(f"{wh}/orders?q=%E6%9D%BE&period=month&cancelled=1"), get(f"{wh}/same-lot?lot_no=L0001"), get(f"{wh}/same-lot?lot_no="),
        post(f"{wh}/send", **{**order, "hinmei": ""}), post(f"{wh}/send", **order, comment="よろしく"), ("CALL", settle, None, None),
        post(f"{wh}/send", **order), post(f"{wh}/send", rows=[{**order, "lot_no": "L5"}, {**order, "lot_no": "L5", "hinmei": "松板"}], confirm_duplicate=True),
        ("CALL", settle, None, None), get(f"{wh}/orders"), get(f"{wh}/comments?mgr_no=@L1@"), get(f"{wh}/comments?mgr_no=x"), get(f"{wh}/comments?mgr_no=99"),
        post(f"{wh}/comment", mgr_no="@L1@", text=" 追加の\nコメント "), post(f"{wh}/comment", mgr_no="@L1@", text=""), post(f"{wh}/comment", mgr_no=99, text="x"), post(f"{wh}/comment", text="x"),
        ("CALL", settle, None, None), post(f"{wh}/cancel", mgr_no="@L5/木製パレット 1100x1100@"), post(f"{wh}/cancel", mgr_no="@L5/木製パレット 1100x1100@"), post(f"{wh}/cancel", mgr_no="x"), post(f"{wh}/confirm", mgr_no="@L1@"),
        get("/api/cut-requests"), post("/api/cut-requests/cancel", id="cut1"), post("/api/cut-requests/cut", id="cut1"), get("/report/cut-sent/cut1"), get("/report/cut-sent/%E7%84%A1%E3%81%84"),
        ("CALL", settle, None, None),
        # ほかの端末が先に確認した・コメントを書いた
        ("CALL", other_pc("UPDATE 資材パレット注文管理 SET 確認済み = '1', 確認日時 = '2026-12-31 10:00:00' WHERE LotNo = 'L1'",
                          "INSERT INTO 発注コメント (発注キー, コメントID, 書いた端末, 書いた側, 本文, 書いた日時) SELECT 発注キー, 'c-other', 'PC9', '倉庫', '倉庫から', '2026-12-31 10:01:00' FROM 資材パレット注文管理 WHERE LotNo = 'L5' AND 品名 = '松板'"), None, None),
        post(f"{wh}/cancel", mgr_no="@L1@"), get(f"{wh}/orders"), post(f"{wh}/comment", mgr_no="@L1@", text="もう書けない"), get(f"{wh}/comments?mgr_no=@L5/松板@"), get(f"{wh}/comments?mgr_no=@L5/松板@"), ("CALL", settle, None, None),
        post("/api/mode", mode="material"),
        get(f"{wh}/orders"), post(f"{wh}/send", **order), post(f"{wh}/cancel", mgr_no="@L5/松板@"), post(f"{wh}/confirm", mgr_no="@L5/松板@"), post(f"{wh}/confirm", mgr_no="@L5/松板@"), post(f"{wh}/unconfirm", mgr_no="@L5/松板@"), post(f"{wh}/unconfirm", mgr_no="@L5/松板@"),
        ("CALL", settle, None, None), post(f"{wh}/comments/read-all"), post(f"{wh}/comments/read-all"), get("/api/cut-requests"), get("/report/cut-sent/cut1"), post("/api/cut-requests/cut", id="cut1"), ("CALL", settle, None, None), post("/api/cut-requests/cut", id="cut2"), ("CALL", settle, None, None), post("/api/cut-requests/cut", id="cut1"),
        post("/api/cut-requests/cut", id="x"), get("/report/cut-sent/cut2"), ("CALL", settle, None, None),
        # 共有が見えない間に押す → 見えたら届く
        ("CALL", hide, None, None), post(f"{wh}/confirm", mgr_no="@L5/松板@"), post("/api/cut-requests/cut", id="cut3"), ("CALL", lambda _l: time.sleep(0.5), None, None), get(f"{wh}/orders"), ("CALL", show, None, None),
        ("POST", f"{wh}/refresh?only_if_changed=1", None, None), post(f"{wh}/comment", mgr_no="@L5/木製パレット 1100x1100@", text="x"), ("POST", f"{wh}/refresh", None, None), ("CALL", settle, None, None),
        post(f"{wh}/export", kind="summary", start="2020-01-01", end="2099-12-31"), post(f"{wh}/export", kind="rows", start="2020-1-1", end="2099-12-31"), post(f"{wh}/export", kind="rows", start="x", end=""), post(f"{wh}/export", kind="", start="2020-01-01", end="2020-01-02"),
        get(f"{wh}/orders?cancelled=1"), ("PUT", f"{wh}/orders", None, None), get("/api/_rust/catch-up"), get("/warehouse"),
    ]
    return out


# ------------------------------------------------------------------ 業3 予定ロット・業11 日報
def nippou(*rows):
    """日報データ(HVC)を書き直す。"""
    def work(local: Path) -> None:
        folder = local / "nippou"
        folder.mkdir(exist_ok=True)
        path = folder / "日報データ.sqlite3"
        path.unlink(missing_ok=True)
        conn = sqlite3.connect(str(path))
        conn.execute('CREATE TABLE "T_日報明細_HVC" (報告日, 直, 頁, 行番号, LOT, KZ, KH, SZ, SH, MAI)')
        today = time.strftime("%Y/%m/%d")
        conn.executemany('INSERT INTO "T_日報明細_HVC" VALUES (?,?,?,?,?,?,?,?,?,?)', [(today, 1, 1, i, lot, kz, "", "", "", mai) for i, (lot, kz, mai) in enumerate(rows)])
        conn.commit()
        conn.close()
        time.sleep(0.05)
    return work


def steps_plans() -> list:
    js = "application/json"

    def post(path, **body):
        return ("POST", path, json.dumps(body, ensure_ascii=False), js)

    def get(path):
        return ("GET", path, None, None)
    plan, lots, rest = "/api/warehouse/lot-plan", "/api/lot/plans", ("CALL", settle, None, None)
    elsewhere = other_pc("INSERT INTO 予定ロット (予定ID, LotNo, ライン, 状態, 送った端末, 送った人, 送った日時, 要約) VALUES ('other1', 'L7', 'ＨＶＣ', '予定', 'PC9', '', '2099-01-01 08:00:00', '')",
                         "INSERT INTO 予定ロット (予定ID, LotNo, ライン, 状態, 送った端末, 送った人, 送った日時, 要約) VALUES ('other2', 'L1', 'LVC', '予定', 'PC9', '', '2099-01-01 08:00:01', '')")
    return [
        post("/api/mode", mode="field"), get(lots), get(f"{plan}?lot_no=L1"), post(plan, lot_no="L1", line=""), post(plan, lot_no="", line="HVC"), post(plan, lot_no="L1", line="L1"),
        post(plan, lot_no="TST0001", line="HVC"), post(plan, lot_no="l1", line="ＨＶＣ"), post(plan, lot_no="L1", line="HVC"), rest, post(plan, lot_no="L1", line="L-1"), post(plan, lot_no="L2", line="HVC"), post(plan, lot_no="L3", line="HVC"),
        post(plan, lot_no="L4", line="LVC"), rest, get(f"{plan}?lot_no=L1"), get(f"{lots}?refresh=1"), post(f"{lots}/@P:L2@/seen", opened=True), post(f"{lots}/@P:L2@/seen"), post(f"{lots}/@P:L3@/seen", opened=False), post(f"{lots}/nai/seen"),
        post(f"{lots}/@P:L4@/done"), rest, post(f"{lots}/@P0:L4@/done"), post(f"{lots}/@P0:L1@/done"), post(f"{lots}/nai/done"), get(f"{plan}?lot_no=L4"), post(f"{plan}/cancel", lot_no="L1"), post(f"{plan}/cancel", lot_no="L1"), rest,
        # ほかの端末が入れた → 見張りで届く。共有が見えない間に入れた分は残したまま
        ("CALL", elsewhere, None, None), get(f"{lots}?refresh=1"), ("CALL", hide, None, None), post(plan, lot_no="L8", line="LVC"), post(f"{lots}/other1/done"), get(f"{lots}?refresh=1"), ("CALL", show, None, None), get(f"{lots}?refresh=1"), rest, get(f"{lots}?refresh=1"),
        # 日報: L2 の後に別のロット → 作業済み。L3 はまだ
        post("/api/settings/nippou-done"), ("CALL", nippou(("L2", "8", "5"), ("L3", "9", "")), None, None), post("/api/settings/nippou-done"), get("/api/settings/nippou-done"), rest, post("/api/settings/nippou-done"), get(lots), get("/lot"), get("/warehouse"),
    ]


# ------------------------------------------------------------------ 業6 パレット適合設定
def make_fit_share(folder: Path) -> None:
    """閾値マスタ(7表)と、パレットの入った梱包資材マスタ。値は現場の写しと同じく文字で入れる。"""
    from tests.test_fit_setting import UNTYPED_MASTER_DDL, _ddl, make_threshold
    from packaging_tool import import_specs
    path = make_share(folder)
    make_threshold(folder / "PalletThresholdMaster.sqlite3", untyped=True)
    conn = sqlite3.connect(str(path))
    for name in ("PalletMaster", "PalletPatterns", "パレット限定条件"):
        conn.execute(f'DROP TABLE IF EXISTS "{name}"')
    conn.executescript(UNTYPED_MASTER_DDL)
    for sql in _ddl(import_specs.PALLET_LIMIT_TABLE):
        conn.execute(sql)
    rows = [(1035, 3150, "", "", "", "0", "P-1", "台"), (1035, 3150, "", "", "", "0", "P-2", "枚"), (1035, 3150, "", "", "A-1", "4", "", "台"), (1035, 2000, "一般", "", "", "0", "P-3", "台"),
            (1219, 2438, "4×8", "", "", "0", "P-4", "台"), (1000, 2000, "", "Z9 ﾊﾟﾚｯﾄ台", "", "0", "P-5", "台"), (1524, 3048, "自動車", "", "", "0", "P-6", "台")]
    conn.executemany('INSERT INTO PalletMaster ("管理番号", "幅", "丈", "業界", "記号", "位置", "在庫数", "コード", "単位", "更新日時", "リスト管理", "桁数", "脚数", "備考")'
                     " VALUES (?,?,?,?,?,?,?,?,?,'2026/01/01 00:00:00',?,'0','0','')", [(str(n), *map(str, r), "" if r[4] else "要") for n, r in enumerate(rows, 1)])
    conn.execute('INSERT INTO "パレット限定条件" (包装仕様NO, 業界, パレット幅, パレット丈, 更新日時) VALUES (\'1P0001\', \'\', 1035, 3150, \'2026/01/01 00:00:00\')')
    conn.commit()
    conn.close()


def fit_elsewhere(sql: str):
    """ほかの端末が閾値マスタを直した。"""
    def work(local: Path) -> None:
        conn = sqlite3.connect(str(local / "share" / "PalletThresholdMaster.sqlite3"), timeout=30)
        conn.executescript(sql)
        conn.commit()
        conn.close()
    return work


def steps_fit() -> list:
    js, out = "application/json", []

    def post(path, **body):
        out.append(("POST", f"/api/pallet-fit/{path}", json.dumps(body, ensure_ascii=False), js))

    def fit(w, l, group, r, option=None):
        post("plan", width=w, length=l, group=group, w_min=r[0], w_max=r[1], l_min=r[2], l_max=r[3], **({"option": option} if option else {}))
    out.append(("GET", "/api/pallet-fit/history", None, None))
    for w, l in ((1035, 3150), ("1219", 2438), (1000, 2000), (1035, 99), (0, 1)):
        post("find", width=w, length=l)
    post("apply", plan_id="@PLAN@")                   # まだ直せない(現場モード・認証なし)
    fit(1035, 3150, "一般|", (991, 1020, 3101, 3140), "split")
    post("apply", plan_id="@PLAN@")
    out += [("POST", "/api/mode", '{"mode": "material"}', js), ("POST", "/api/settings/admin-auth", json.dumps({"password": "@ADMIN@"}), js)]
    post("check", plan_id="@PLAN@", width=1020, length=3120)
    post("check", plan_id="nai", width=1020, length=3120)
    post("apply", plan_id="@PLAN@")
    post("apply", plan_id="@PLAN@")                   # 同じ物を2回送る
    post("find", width=1035, length=3150)
    post("undo", log_no=1)
    post("undo", log_no=1)
    fit(1219, 2438, "4×8|", (1100, 1219, 2300, 2420))
    out.append(("CALL", fit_elsewhere("UPDATE PalletIndustryMaster SET 備考 = 'ほか'; UPDATE PalletSymbolMaster SET 備考 = 'ほか'; UPDATE PalletComboMaster SET 備考 = 'ほか'"), None, None))
    post("apply", plan_id="@PLAN@")                   # 見本のあとに、ほかの端末が直した
    fit(1000, 2000, "一般|Z9", (900, 980, 1900, 1985), "add_symbol")
    post("apply", plan_id="@PLAN@")
    fit(1524, 3048, "自動車|", (1400, 1510, 2900, 3030))
    post("apply", plan_id="@PLAN@")
    post("plan", kind="size", width=1035, length=3150, group="一般|", new_width=1045, new_length=3160, stock="keep", limit="move")
    post("check", plan_id="@PLAN@", width=1030, length=3140)
    post("apply", plan_id="@PLAN@")
    post("plan", kind="size", width=1035, length=2000, group="一般|", new_width=1035, new_length=2010, codes={"P-3": "P-33"})
    post("apply", plan_id="@PLAN@")
    # 閾値マスタが書けない(途中で切れる)
    fit(1219, 2438, "4×8|", (1100, 1209, 2300, 2420))
    out.append(("CALL", fit_elsewhere("".join(f"CREATE TRIGGER x{i} BEFORE UPDATE ON {t} BEGIN SELECT RAISE(ABORT, '途中で切れた'); END;" for i, t in enumerate(
        ("PalletIndustryMaster", "PalletSymbolMaster", "PalletComboMaster")))), None, None))
    post("apply", plan_id="@PLAN@")
    out.append(("CALL", fit_elsewhere("DROP TRIGGER x0; DROP TRIGGER x1; DROP TRIGGER x2"), None, None))
    post("apply", plan_id="@PLAN@")
    post("undo", log_no=5)
    out += [("GET", "/api/pallet-fit/history", None, None), ("GET", "/pallet-fit", None, None)]
    return out


# ------------------------------------------------------------------ 業1 マスタ管理
def make_master_share(folder: Path) -> None:
    """業6 の共有に、型のある表・列名の違う表・よその表・持ってきた表・前の版の看板置き場を足す。"""
    make_fit_share(folder)
    conn = sqlite3.connect(str(folder / "梱包資材マスタ.sqlite3"))
    conn.executescript("""
        DROP TABLE IF EXISTS BoardMaster; DROP TABLE IF EXISTS 外注条件明細; DROP TABLE IF EXISTS 看板置き場;
        CREATE TABLE BoardMaster (管理番号 INTEGER PRIMARY KEY, ボード幅 INTEGER, ボード丈 INTEGER, ボードタイプ TEXT, データラベル TEXT);
        INSERT INTO BoardMaster VALUES (1, 900, 1800, 'ハードボード', 'lblItem1'), (2, 1200, 2400, 'IKボード', ''), (3, 1000, 2000, 'IKボード', NULL);
        CREATE TABLE 外注条件明細 (名前違い TEXT); INSERT INTO 外注条件明細 VALUES ('大事');
        CREATE TABLE 看板置き場 (ID, 看板 TEXT, 資材の注記 TEXT, 置き場 TEXT, 有効 INTEGER, 並び順 INTEGER, 備考 TEXT, 更新日時 TEXT);
        INSERT INTO 看板置き場 VALUES (NULL, '看板_L1', '', 'lblItem1,lblItem2,lblItem3,lblItem30,lblItem31', 1, 1, '', '');
        CREATE TABLE よその表 (a, b); INSERT INTO よその表 VALUES (1, '10'), (2, '9'), (3, 'x');
        CREATE TABLE ツールで足した表 (表 TEXT PRIMARY KEY, 元 TEXT); INSERT INTO ツールで足した表 VALUES ('持ってきた', '');
        CREATE TABLE 持ってきた (番号, 名前); INSERT INTO 持ってきた VALUES (1, 'あ'), (2, 'い');
        UPDATE PalletMaster SET コード = 'P-1' WHERE コード = 'P-2';
    """)
    conn.commit()
    conn.close()


def master_elsewhere(sql: str):
    """ほかの端末が梱包資材マスタを直した・途中で切れるまね。"""
    def work(local: Path) -> None:
        conn = sqlite3.connect(str(share_of(local)), timeout=30)
        conn.executescript(sql)
        conn.commit()
        conn.close()
    return work


def steps_master() -> list:
    from urllib.parse import quote
    js, out = "application/json", []

    def post(path, **body):
        out.append(("POST", f"/api/master/{path}", json.dumps(body, ensure_ascii=False), js))

    def look(**args):
        out.append(("GET", "/api/master/browse?" + "&".join(f"{k}={quote(str(v))}" for k, v in args.items()), None, None))

    def other(sql):
        out.append(("CALL", master_elsewhere(sql), None, None))
    board = {"管理番号": 1, "ボード幅": 900, "ボード丈": 1800, "ボードタイプ": "ハードボード", "データラベル": "lblItem1"}
    look()
    for args in ({"table": "PalletMaster", "dup": 1}, {"table": "PalletMaster", "sort": "幅", "sort_dir": "desc"}, {"table": "PalletDakeThreshold"}, {"table": "よその表", "sort": "b"},
                 {"table": "BoardMaster", "q": "IK"}, {"table": "看板置き場"}, {"table": "持ってきた"}, {"table": "外注条件明細"}, {"table": "外注条件"}, {"table": "無い"}):
        look(**args)
    out.append(("GET", "/api/master/access?table=BoardMaster", None, None))
    post("row/save", table="BoardMaster", key=1, values={"ボード幅": "950"}, was=board)            # 認証なし
    out.append(("POST", "/api/settings/admin-auth", json.dumps({"password": "@ADMIN@"}), js))
    out.append(("GET", "/api/master/access?table=BoardMaster", None, None))
    post("row/save", table="BoardMaster", key=1, values={"ボード幅": "950"}, was=board)
    post("row/save", table="BoardMaster", key=1, values={"ボード幅": "950"}, was=board)            # 同じ物を2回送る
    other("UPDATE BoardMaster SET ボード丈 = 2500 WHERE 管理番号 = 2")
    post("row/save", table="BoardMaster", key=2, values={"ボード幅": "1"}, was={"ボード丈": 2400})    # ほかの端末が直した
    other("CREATE TRIGGER x BEFORE UPDATE ON BoardMaster BEGIN SELECT RAISE(ABORT, '途中で切れた'); END;")
    post("row/save", table="BoardMaster", key=3, values={"ボード幅": "1", "データラベル": "a"}, was={"ボード丈": 2000})
    other("DROP TRIGGER x")
    post("row/save", table="BoardMaster", key=3, values={"ボード幅": "abc"})
    post("row/add", table="BoardMaster", values={"ボード幅": "1100", "ボード丈": "2100", "ボードタイプ": "IKボード"}, q="IK", sort="ボード幅")
    post("row/delete", table="BoardMaster", key=3, was={"ボード丈": 2000})
    post("row/delete", table="BoardMaster", key=3, was={"ボード丈": 2000})
    post("row/save", table="PalletMaster", key=1, values={"幅": "1", "在庫数": "3"})
    post("row/save", table="PalletMaster", key=1, values={"在庫数": "3", "備考": "直した"})
    post("row/add", table="PalletMaster", values={"幅": "1100", "丈": "1100", "コード": "P-9", "単位": "台"})
    post("row/add", table="PalletDakeThreshold", values={"備考": "x"})
    post("row/save", table="PalletSymbolMaster", key=1, values={"備考": "直した"})
    post("row/add", table="看板置き場", values={"看板": "看板_L1", "置き場": "lblItem9"})
    post("row/delete", table="プロテック条件", key=1)
    post("row/save", table="持ってきた", key=1, values={"番号": "20", "名前": ""}, was={"番号": 1, "名前": "あ"})
    post("table/create", table="外注条件")
    post("table/create", table="外注条件")
    post("table/create", table="PalletMaster")
    post("table/rebuild", table="外注条件明細")
    post("table/rebuild", table="外注条件明細")
    post("column/add", table="BoardMaster", name="予備", kind="int", initial="5")
    post("column/add", table="BoardMaster", name="予備", kind="int", initial="5")
    post("column/add", table="BoardMaster", name="a[b", kind="text", initial="")
    post("row/save", table="BoardMaster", key=1, values={"予備": "8"})
    post("table/drop", table="よその表", confirm="違う")
    post("table/drop", table="よその表", confirm="よその表")
    post("table/drop", table="BoardMaster", confirm="BoardMaster")
    post("table/drop", table="持ってきた", confirm="持ってきた")
    other("DROP TABLE プロテック条件; UPDATE 看板置き場 SET ID = NULL WHERE rowid = 2")
    out += [("POST", "/api/settings/import", '{"target": "master"}', js), ("JOB", "/api/jobs", None, None)]
    look(table="プロテック条件")
    look(table="看板置き場")
    look(table="BoardMaster")
    return out


# ------------------------------------------------------------------ 業2 取り込み
def write_source(path: Path, tables: dict) -> None:
    """見本(`rust_golden.import_files`)の表を1つのファイルに書く。"""
    from packaging_tool.source_db import quote_identifier as q
    path.parent.mkdir(parents=True, exist_ok=True)
    path.unlink(missing_ok=True)
    conn = sqlite3.connect(str(path))
    dec = lambda v: float(v["f"]) if isinstance(v, dict) and "f" in v else bytes.fromhex(v["b"]) if isinstance(v, dict) else v   # noqa: E731
    for t, d in tables.items():
        conn.execute(f"CREATE TABLE {q(t)} ({', '.join(map(q, d['cols']))})")
        conn.executemany(f"INSERT INTO {q(t)} VALUES ({', '.join('?' * len(d['cols']))})", [[dec(v) for v in r] for r in d["rows"]])
    conn.commit()
    conn.close()


def import_sources() -> dict:
    import random

    import rust_golden
    return rust_golden.import_files(random.Random(5))


def make_import_places(local: Path, *, second: bool = False) -> None:
    """マスタ3ファイルと仕掛台帳(1つ目・2つ目の置き場所)。`second` は中身を入れ替えた2回目。"""
    from packaging_tool import import_specs, pallet_threshold
    f = import_sources()
    master = {**f["マスタ"], **f["実績2" if second else "実績1"]}
    write_source(share_of(local), master)
    write_source(local / "share" / "看板マスタ.sqlite3", f["看板"])
    write_source(local / "share" / "PalletThresholdMaster.sqlite3", {
        t: {"cols": list(rows[0]), "rows": [list(r.values()) for r in rows]} for t, rows in pallet_threshold.SEED.items() if t in import_specs.THRESHOLD_TABLES})
    for name, a, b in (("SIKALOT", "ロット1", "ロット2"), ("SIKAHIKI", "引当1", "引当2"), ("SIKAODR", "受注1", "受注2")):
        write_source(local / "lot1" / f"{name}.sqlite3", f[a])
        write_source(local / "lot2" / f"{name}.sqlite3", f[b])
    if second:
        (local / "lot1" / "SIKALOT.sqlite3").write_bytes(b"SQLite format 3\0" + b"x" * 300)
        (local / "lot1" / "SIKAODR.sqlite3").unlink()
    time.sleep(0.05)


def steps_import() -> list:
    js = "application/json"

    def run_job(target: str):
        return [("POST", "/api/settings/import", json.dumps({"target": target}), js), ("JOB", "/api/jobs", None, None)]
    return [*run_job("all"), *run_job("master"), *run_job("lot"), ("POST", "/api/settings/import", '{"target": "x"}', js),
            ("CALL", lambda l: make_import_places(l, second=True), None, None), *run_job("lot"), *run_job("all"),
            # 手元で書いた未送信があるとき(先に送ってから取り込む)
            ("SQL", "INSERT INTO 発注コメント (発注キー, コメントID, 書いた端末, 書いた側, 本文, 書いた日時) VALUES ('K', 'mine', 'PC1', '現場', '手元で書いた', '2026-12-31 08:00:00')", None, None),
            *run_job("master"), ("CALL", hide, None, None), *run_job("all"), ("CALL", show, None, None), *run_job("all"),
            ("GET", "/api/warehouse/orders", None, None)]


def tables_for(part: str) -> list[str]:
    return {"業10": ["メモシート", "メモセル"], "業9": [], "業8": ["資材パレット注文管理", "発注コメント", "発注コメント既読", "発注コメント閲覧", "切断依頼", "切断依頼状態"],
            "業2": ["*"], "業6": ["PalletMaster", "PalletHabaThreshold", "PalletDakeThreshold", "PalletSymbolMaster", "PalletIndustryMaster", "パレット限定条件"], "業3": ["予定ロット", "予定ロット確認"],
            "業1": ["BoardMaster", "PalletMaster", "プロテック条件", "看板置き場", "パレット限定条件", "外注条件", "外注条件明細", "PalletSymbolMaster"]}[part]


_SPEC_LOCK = threading.Lock()


def prepare(part: str, local: Path) -> dict:
    """区切りの準備(業9 は試験用の閲覧システムを立てて、取得先を設定に書く)。"""
    if part == "業2":
        make_import_places(local)
        return {"auto_import_on_start": True, "master_db_dir": str(local / "share"), "kanban_db_dir": str(local / "share"), "threshold_db_dir": str(local / "share"),
                "lot_db_dir": str(local / "lot1"), "lot_db_dir2": str(local / "lot2"), "export_dir": str(local / "out")}
    if part == "業3":
        path = make_share(local / "share")
        conn = sqlite3.connect(str(path))
        from packaging_tool import sync_writeback
        conn.execute("DROP TABLE IF EXISTS 予定ロット")
        conn.execute(sync_writeback.SHARED_TABLE_DDL["予定ロット"])
        conn.commit()
        conn.close()
        return {"auto_import_on_start": True, "master_db_dir": str(local / "share"), "nippou_db_dir": str(local / "nippou"), "export_dir": str(local / "out")}
    if part in ("業6", "業1"):
        (make_fit_share if part == "業6" else make_master_share)(local / "share")
        return {"auto_import_on_start": True, "master_db_dir": str(local / "share"), "threshold_db_dir": str(local / "share"), "export_dir": str(local / "out")}
    if part == "業8":
        make_share(local / "share")
        return {"auto_import_on_start": False, "master_db_dir": str(local / "share"), "export_dir": str(local / "out")}
    if part != "業9":
        return {"auto_import_on_start": False}
    global _SPEC
    with _SPEC_LOCK:                                  # 2本が同時に準備する。閲覧システムは1つだけ立てる(ポートが答えに入る)
        if "_SPEC" not in globals():
            import rust_golden
            rust_golden.SPEC_MAX_BYTES = 20 * 1024 * 1024
            _SPEC = rust_golden.spec_server()
            _SPEC.delay = 0.5                         # 「取り直す」の答え(取得しています)より先に取り終わらない
    return {"auto_import_on_start": False, "spec_sheet_url": f"http://127.0.0.1:{_SPEC.server_address[1]}/spec/{{no}}"}


def _closed_port() -> int:
    import rust_golden
    return rust_golden.free_port()


CLOSED = _closed_port()
FETCHED = re.compile(r'"fetched_at":(?!0\.0[,}])[0-9.e+]+')


def send(url: str, method: str, path: str, body: str | None, ctype: str | None) -> tuple[int, str]:
    origin = url.rstrip("/")
    data = body.encode("utf-8") if body is not None else None
    req = urllib.request.Request(origin + path, data=data, method=method)
    req.add_header("Origin", origin)
    req.add_header("Sec-Fetch-Site", "same-origin")
    if ctype:
        req.add_header("Content-Type", ctype)
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            data = r.read()
            kind = r.headers.get("Content-Type", "")
            return r.status, data.decode("utf-8") if "json" in kind or "html" in kind else f"{kind} {r.headers.get('Content-Disposition', '')} {data.hex()}"
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8")


IDS = re.compile(r"(?<![0-9a-f])(?:[0-9a-f]{64}|[0-9a-f]{12}|[0-9a-f]{32}|[0-9a-f]{16})(?![0-9a-f])")
# 手元の管理番号は、裏の取り込み(総入れ替え)が何回走ったかで振り直される(Python 同士でも動く)
MGR = re.compile(r'("mgr_no"|"\\u7ba1\\u7406\\u756a\\u53f7"|"管理番号"): ?\d+')
# 「倉庫が確認を外しました(元の確認日時: 2027-01-01 08:40)」。秒が無いので STAMP に掛からず、2つの側が分をまたぐと違って見える
UNCHECKED = re.compile(r"((?:元の確認日時|\\u5143\\u306e\\u78ba\\u8a8d\\u65e5\\u6642): )\d{4}-\d{2}-\d{2} \d{2}:\d{2}(?!:?\d)")
CLOCK = re.compile(r"(?<!\d)\d{2}/\d{2} \d{2}:\d{2}(?!\d)|(?<!\d)\d{8}_\d{6}(?!\d)")


def mask(text: str, local: Path, url: str = "") -> str:
    """動くもの(日時・番号・置き場所・ポート)をそろえる。"""
    esc = json.dumps(str(local))[1:-1]
    for a in {esc, str(local), str(local).replace("\\", "/")}:
        text = text.replace(a, "<D>")
    if url:
        text = text.replace(url.rstrip("/"), "<URL>")
    text = MGR.sub(r"\1<番号>", text)
    text = re.sub(r"(_旧_|_\\u65e7_)\d{14}(?!\d)", r"\1<日時>", text)          # 作り直した表の控えの名前
    text = re.sub(r"dataEpoch: \d+", "dataEpoch: <回数>", text)
    text = UNCHECKED.sub(r"\1<日時>", text)
    return CLOCK.sub("<日時>", IDS.sub("<ID>", STAMP.sub("<日時>", text)))


def dump(db: Path, tables: list[str], root: Path | None = None) -> dict:
    conn = sqlite3.connect(str(db))
    try:
        return {t: [[mask(v, root or Path("/無い")) if isinstance(v, str) else v for v in row]
                    for row in conn.execute(f'SELECT * FROM "{t}" ORDER BY rowid')] for t in tables}
    finally:
        conn.close()


def run(exe: Path, part: str, python: bool) -> dict:
    local = Path(tempfile.mkdtemp(prefix=f"pt_part_{'py' if python else 'rs'}_"))
    (local / "data").mkdir(parents=True)
    (local / "data" / "user_config.json").write_text(json.dumps(prepare(part, local)), encoding="utf-8")
    if python:
        (local / "data" / "rust_off.txt").write_text(part + "\n" + ("業11\n" if part == "業3" else ""), encoding="utf-8")
    env = dict(os.environ, PACKAGING_TOOL_LOCAL_DIR=str(local), PACKAGING_TOOL_QUIET="1", PACKAGING_TOOL_ADMIN_PASSWORD="shiken")
    for name in ("PACKAGING_TOOL_DB_PATH", "PACKAGING_TOOL_CONFIG_PATH", "PACKAGING_TOOL_LOG_DIR"):
        env.pop(name, None)                        # 見本作り(rust_golden)の置き場所を exe に渡さない
    proc, ready = start(exe, env)
    children = python_pids(proc.pid)               # 起こしている Python(Rust だけで動いていれば無い)
    answers, plan_id = [], "nai"                   # 業6 の見本の番号(いちばん新しいもの)
    URLS[local] = ready["url"]
    try:
        for method, path, body, ctype in steps_for(part):
            if method == "POST" and path.startswith("/api/memo/") and path.endswith("/delete"):
                # 消した一覧は**消した秒**の新しい順。同じ秒に2つ消えるかどうかで順が変わるので、必ず別の秒にする
                time.sleep(1.02 - time.time() % 1)
            if method == "POST" and path.startswith(("/api/warehouse/lot-plan", "/api/warehouse/send")):
                time.sleep(1.02 - time.time() % 1)        # 予定・発注の一覧は送った**秒**の新しい順
            if method == "SQL":
                conn = sqlite3.connect(str(local / "data" / "packaging_tool.db"), timeout=30)
                conn.execute(path)
                conn.commit()
                conn.close()
                continue
            if method == "CALL":
                path(local)
                continue
            if part in ("業6", "業1") and body:
                body = body.replace("@PLAN@", plan_id).replace("@ADMIN@", env["PACKAGING_TOOL_ADMIN_PASSWORD"])
            path, body = numbers(path, local), numbers(body, local)
            if method == "SET":                       # 取得先を変える(業9)
                conf = json.loads((local / "data" / "user_config.json").read_text(encoding="utf-8"))
                conf["spec_sheet_url"] = {"refused": f"http://127.0.0.1:{CLOSED}/spec/{{no}}",
                                          "dns": "http://nohost.invalid/spec/{no}"}[path]
                (local / "data" / "user_config.json").write_text(json.dumps(conf), encoding="utf-8")
                continue
            if method == "JOB":                       # 仕事が終わるまで待って、結果を見る
                end = time.time() + 60
                while True:
                    status, text = send(ready["url"], "GET", path, None, None)
                    if '"running":true' not in text.replace(" ", "") or time.time() > end:
                        break
                    time.sleep(0.1)
                text = kanban_order(text)
                text = re.sub(r'"(elapsed_sec|started_at|finished_at|id|epoch)":[^,}]+', r'"\1":<動く>', text)
            elif method == "WAIT":                      # 取り終わるまで聞き直す
                end = time.time() + 30
                while True:
                    status, text = send(ready["url"], "GET", path, None, None)
                    if '"state":"loading"' not in text or time.time() > end:
                        break
                    time.sleep(0.2)
            else:
                status, text = send(ready["url"], method, path, body, ctype)
            if part == "業6" and path.endswith("/plan") and status == 200:
                plan_id = json.loads(text)["plan"]["id"]
            if part in ("業8", "業2", "業3", "業1"):      # 裏の仕事と次の要求の順で結果が変わらないように
                settle(local, sent=False)
            text = mask(FETCHED.sub('"fetched_at":"<時刻>"', text), local, ready["url"])
            text = re.sub(r'"elapsed_sec":[0-9.]+', '"elapsed_sec":<秒>', text)
            answers.append([method, mask(path, local), status, text if status != 500 else "(500)"])
    finally:
        subprocess.run([str(exe), "--stop", "--force"], env=env, capture_output=True, timeout=60)
        proc.wait(timeout=60)
    logs = "\n".join(p.read_text(encoding="utf-8", errors="replace") for p in (local / "logs").rglob("*.log")) if (local / "logs").exists() else ""
    cache = sorted(str(p.relative_to(local)) + ":" + str(p.stat().st_size) for p in (local / "cache").rglob("*.bin")) if (local / "cache").exists() else []
    tables = tables_for(part)
    if tables == ["*"]:                              # 手元の表ぜんぶ(取り込みの時刻・番号だけの表は除く)
        conn = sqlite3.connect(str(local / "data" / "packaging_tool.db"))
        tables = [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
        conn.close()
    db = dump(local / "data" / "packaging_tool.db", tables, local) if tables else {"cache": cache}
    if part == "業2":
        db.pop("Access取込記録", None)                # ファイルの時刻
        db["仕掛ロット_コース不明"].sort()
        db.update({f"共有.{k}": v for k, v in dump(share_of(local), ["発注コメント", "パレット実績ヘッダ", "資材パレット注文管理"]).items()})
        text = "\n".join(p.read_text(encoding="utf-8") for p in sorted((local / "logs").rglob("*取り込み診断*")))
        # 裏の仕事(アクセス権限の読み直し)の行が割り込む位置は動くので、行の集まりとして比べる
        lines = [re.sub(r"^\d\d:\d\d:\d\d |\(\d+\.\d秒\)", "", mask(x, local)) for x in text.splitlines()]
        db["取り込みの記録"] = sorted(once(lines, "アクセス権限"))
        db["アクセス権限"] = [r[1:] for r in db["アクセス権限"]]      # 番号は読み直した回数で動く
    top = {k: v[0][0] for k, v in db.items() if part == "業8" and v}
    if part == "業8":                               # 手元の番号(先頭の列)は動くので外して比べる
        db = {k: [r[1:] if k != "発注コメント既読" else r for r in v] for k, v in db.items()}
    if part == "業3":
        for k, v in dump(share_of(local), ["予定ロット"]).items():
            db[f"共有.{k}"] = [r[1:] for r in v]
        # 手元の番号は、裏の取り込みが何回走ったかで動くので外す(共有の番号と並びは見る)
        db["予定ロット"] = [r[1:] for r in db["予定ロット"]]
    if part in ("業6", "業1"):                       # 閾値マスタと梱包資材マスタの全部の表・控えの数
        for name in ("PalletThresholdMaster", share_of(local).stem):
            path = local / "share" / f"{name}.sqlite3"
            conn = sqlite3.connect(str(path))
            names = [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
            conn.close()
            db.update({f"共有.{mask(k, local)}": [[mask(v, local) if isinstance(v, str) else v for v in r] for r in rows] for k, rows in dump(path, names).items()})
        # 控えの名前は秒まで。同じ秒に2回写すと1つになるので、数ではなく種類を比べる
        db["控え"] = sorted({re.sub(r"\d{8}_\d{6}", "<日時>", p.name) for p in (local / "backup").rglob("*パレット適合設定*" if part == "業6" else "*")})
        if part == "業1":                            # 手元の番号は、裏の取り込みが何回走ったかで動く
            for k in tables:
                db[k] = [r[1:] for r in db[k]]
            db["取り込み診断"] = [mask(x[9:], local) for p in sorted((local / "logs").rglob("*取り込み診断*")) for x in p.read_text(encoding="utf-8").splitlines() if "表を消した" in x]
    if part == "業8":                               # 共有の表ぜんぶと、書き出した CSV
        conn = sqlite3.connect(str(share_of(local)))
        names = [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
        conn.close()
        db.update({f"共有.{k}": v for k, v in dump(share_of(local), names).items()})
        db["csv"] = [mask(p.read_bytes().decode("utf-8"), local) for p in sorted((local / "out").rglob("*.csv"))]
    return {"answers": answers, "db": db, "errors": [x for x in logs.splitlines() if "| ERROR |" in x or "Traceback" in x],
            "trail": [mask(x, local)[:220] for x in (logs + "\n" + shell_log(local)).splitlines() if re.search("取り込み直し|反映|送れ|頼まれた|WARNING", x)][-40:],
            "python": children, "top": top}


def kanban_order(text: str) -> str:
    """看板マスタの表の進みをそろえる(Python は順の無い集まりで回すので、番号も、一覧の上限に残る表も起動のたびに変わる)。"""
    from packaging_tool import import_specs
    data = json.loads(text)
    for job in [data.get("running"), *data.get("recent", [])]:
        steps = job.get("steps") if isinstance(job, dict) else None
        at = [i for i, s in enumerate(steps or []) if s.get("label") in import_specs.KANBAN_TABLES]
        for i in at:
            steps[i] = {**steps[i], "no": "<順>", "label": "<看板>"}
        for k, v in (job.items() if isinstance(job, dict) else ()):
            if isinstance(v, str) and "\n" in v:
                job[k] = "\n".join(sorted(v.split("\n")))       # 結果の文も、表ごとの行の集まりとして比べる
    return json.dumps(data, ensure_ascii=True, separators=(",", ":"), sort_keys=True)


def once(lines: list[str], table: str) -> list[str]:
    """`table` の記録のかたまり(見出しと、字下げした続き)を、同じ中身なら1つにする。

    アクセス権限は裏でも読み直すので、記録の回数が動く。ほかの表の記録は回数もそのまま比べる。
    """
    out, seen, block = [], set(), []
    for line in [*lines, ""]:
        if block and line.startswith("    "):
            block.append(line)
            continue
        if block and tuple(block) not in seen:
            seen.add(tuple(block))
            out += block
        block = []
        if line.startswith(f"  [{table}]"):
            block = [line]
        elif line:
            out.append(line)
    return out


def shell_log(local: Path) -> str:
    p = local / "logs" / "shell.log"
    return p.read_text(encoding="utf-8", errors="replace") if p.is_file() else ""


def main(argv=None) -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", required=True)
    ap.add_argument("--part", required=True)
    ap.add_argument("--verbose", action="store_true")
    args = ap.parse_args(argv)
    exe = Path(args.exe).resolve()
    from concurrent.futures import ThreadPoolExecutor
    with ThreadPoolExecutor(2) as pool:            # 別の置き場所なので同時に動かせる
        rs, py = pool.map(lambda python: run(exe, args.part, python), (False, True))
    bad = 0
    for a, b in zip(rs["answers"], py["answers"]):
        if a != b:
            bad += 1
            i = next((i for i, (x, y) in enumerate(zip(a[3], b[3])) if x != y), min(len(a[3]), len(b[3])))
            print(f"[NG] {a[0]} {a[1]}: {a[2]} / {b[2]}\n  Rust   …{a[3][max(0, i - 80):i + 250]}\n  Python …{b[3][max(0, i - 80):i + 250]}")
    if len(rs["answers"]) != len(py["answers"]):
        bad += 1
        print("[NG] 答えの数が違う")
    for k in sorted(set(rs["db"]) | set(py["db"])):
        if rs["db"].get(k) != py["db"].get(k):
            bad += 1
            a, b = [(s["db"].get(k) or []) for s in (rs, py)]
            i = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
            for name, x, y in (("Rust", a, b), ("Python", b, a)):
                print(f"  {name} だけにある行:", str([r for r in x if r not in y or x.count(r) > y.count(r)][:6])[:900])
            print(f"[NG] 終わったあとの中身が違う: {k}({len(a)} / {len(b)} 行。{i} 行目から)\n  Rust   {str(a[i:i + 3])[:900]}\n  Python {str(b[i:i + 3])[:900]}")
    for name, side in (("Rust", rs), ("Python", py)):
        if args.part == "業2":                      # わざと書けない・読めない表を混ぜてある。数と中身を比べる
            continue
        for line in side.get("errors", [])[:5]:
            bad += 1
            print(f"[NG] {name} の側でエラーの記録: {line[:300]}")
    if args.part in ("業2", "業3", "業6", "業1"):
        said = [[re.sub(r"^.*?\| ERROR \| (\[\w+\] )?(<[^>]+> )?", "", x).split("エラー")[0] for x in s["errors"] if "| ERROR |" in x] for s in (rs, py)]
        bad += said[0] != said[1]
        print(f"[{'OK' if said[0] == said[1] else 'NG'}] エラーの記録の数と中身が同じ({len(said[0])} / {len(said[1])} 件)")
    print(f"[{'NG' if rs['python'] else 'OK'}] Rust の側は Python を1つも起こしていない / [{'OK' if py['python'] else 'NG'}] 戻した側は Python が答えている")
    bad += bool(rs["python"]) + (not py["python"])
    if bad:
        for name, side in (("Rust", rs), ("Python", py)):
            print(f"--- {name} の側の記録\n" + "\n".join(side["trail"]))
    if args.verbose:
        print("手元の先頭の番号: Rust", rs["top"], "/ Python", py["top"])
    print(f"{args.part}: 要求 {len(rs['answers'])} 件", "結果: OK" if not bad else f"結果: NG ({bad})")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
