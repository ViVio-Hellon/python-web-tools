"""同じ要求を Flask と Rust の画面の受け口(`pt_answers`)に順に送り、答えと手元のDBを突き合わせる

    python tools/screen_compare.py --seeds 0-40 [--steps 60] [--jobs 4] [--exe …/pt_answers]

共有フォルダ役を Python 用と Rust 用に1つずつ作り(無い端末・途中で切れる端末・ほかの端末が書く場合も混ぜる)、実データには触らない。種ごとに別のプロセスで、
手元のDB・設定・要求の並びを作る。要求は直前の(Python の)答えを見て決めるので、行を選ぶ・外すが実際に効く。
時刻・乱数の番号だけは伏せて比べる。食い違ったら、その種・要求・違う所を出して 1 で終わる。
"""
from __future__ import annotations

import argparse
import difflib
import html
import base64
import json
import os
import platform
import random
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import quote, urlencode

ROOT = Path(__file__).resolve().parent.parent
TOKEN = "test-token-abc123"
KNOWN = ("/api/health", "/api/alive")
PYTHON = sys.version.split()[0]
HIDE = [(re.compile(p), r) for p, r in (
    (r"\d{4}[-/]\d\d[-/]\d\d[ T]\d\d:\d\d(:\d\d)?(\.\d+)?", "<日時>"), (r"\b\d\d?/\d\d? \d\d:\d\d\b", "<日時>"), (r"\b\d\d:\d\d:\d\d\b", "<時刻>"),
    (r"(?<![0-9a-zA-Z])[0-9a-f]{12,}(?![0-9a-zA-Z])", "<番号>"), (r"エラー番号 [0-9A-Za-z-]+", "<エラー番号>"), (r"\b1\d{9}\.\d+", "<秒>"), (r"\bE\d{6}-\d{6}-[0-9a-f]+", "<エラー番号>"), (r'"elapsed_sec": ?[0-9.]+', '"elapsed_sec": 0'), (r"終わり \([0-9.]+秒\)", "終わり"), (r"pbkdf2\$\d+\$[^\"]+", "<パスワード>"), (r"(?<!\d)20\d{6}([-_]\d{6})?(?!\d)", "<日>"), (r'"now_ms": ?\d+', '"now_ms": 0'), (r'"uptime_sec": ?[\d.]+', '"uptime_sec": 0'), (r'"pid": ?\d+', '"pid": 0'), (r"__\d+\.json", "__番号.json"), (r'"saved_at": ?[\d.]+', '"saved_at": 0'), (r'"started_at": ?[\d.]+', '"started_at": 0'))]


def hide(text: str) -> str:
    for pattern, mark in HIDE:
        text = pattern.sub(mark, text)
    return text


def side(text: object, to: str) -> str:
    """試験の置き場所の中の「py」「rs」を読み替える。区切りは / でも \\ でも、JSON で重なっていても、URL の形でも"""
    return re.sub(r"(screen\d+_\w+(?:/|\\|%2F|%5C)+)(?:py|rs)(?![A-Za-z0-9_])", lambda m: m[1] + to, str(text), flags=re.I)


# ------------------------------------------------------------------ 手元のDB
DIMS = [(600, 900), (1000, 2000), (1219, 2438), (1525, 3050), (1250, 2500), (1300, 1300), (914, 1829), (1550, 3080), (750, 1050), (1000, 1000)]
SPEC = ["1P1216", "1P1211", "1P1125", "1P1255", "1P1185", "1P0113", "1P0113", "1P0001", "", "1P9999"]
LABELS = ["lblItem1", "lblItem2", "lblItem3", "lblItem4", "lblItem14", "lblItem15", "lblItem17", "lblItem23", "lblItem31", "lblItem99", "拠点L1", "拠点", ""]


def fill(conn: sqlite3.Connection, rnd: random.Random, me: tuple[str, str]) -> None:
    pick = rnd.choice

    def add(table: str, **row) -> None:
        must = {r[1]: r for r in conn.execute(f'PRAGMA table_info("{table}")') if r[3]}
        row = {k: v for k, v in row.items() if v is not None or k not in must}
        row.update({k: "" if r[2] == "TEXT" else 0 for k, r in must.items() if k not in row and r[4] is None and not r[5]})
        conn.execute(f'INSERT INTO "{table}" ({", ".join(chr(34) + k + chr(34) for k in row)}) VALUES ({", ".join("?" * len(row))})', list(row.values()))

    def near(w: int, l: int) -> tuple[int, int]:
        return w - rnd.randrange(8, 60), l - rnd.randrange(8, 90)
    label = lambda: ",".join(pick(LABELS) for _ in range(pick([0, 1, 1, 2])))                   # noqa: E731
    codes = [str(n) for n in range(11111, 11171)]
    for _ in range(pick([0, 12, 40, 60, 60])):
        w, l = pick(DIMS)
        a, b = rnd.randrange(40, 130), rnd.randrange(60, 170)
        add("PalletMaster", 幅=w, 丈=l, 業界=pick(["一般", "一般", "一般", "", "5×10", "4×8", "タイト", "スカシ"]), 記号=pick(["", "", "C1", "強度UP", "強度UP ﾊﾟﾚｯﾄ台 薄板用", "EX2"]), 位置=pick(["", "", "A1", "L-1", "A1", "B2", "a1"]), 在庫数=pick([0, 3, 10]),
            リスト管理=pick(["", "〇"]), 桁数=pick([0, 2, 3, 5]), 脚数=pick([0, 2, 3, 4]), コード=pick(["", "単価表のマトリックス", pick(codes), pick(codes), pick(codes)]), 単位=pick(["台", "台", "台", "枚", ""]), 備考=pick(["", "C1", "薄板用"]), 更新日時="",
            巾適合min=w - a, 巾適合max=w - 5, 丈適合min=l - b, 丈適合max=l - 5)
    for _ in range(pick([0, 20, 40, 60])):
        w, l = pick(DIMS + [(300, 900), (200, 1000), (450, 1200), (100, 2000), (910, 1820), (1000, 1000)])
        add("BoardMaster", ボード幅=w, ボード丈=l, ボードタイプ=pick(["ハードボード", "ハードボード", "ハードボード", "IKボード", "プロテックボード", "拠点"]), データラベル=label())
    for _ in range(pick([0, 6, 12])):
        add("CornerboardMaster", アングル丈=pick([0, 300, 500, 800, 1000, 1050, 1219, 1500, 2000, 2500, 3050]), データラベル=label())
    for table in ("看板_L1", "看板_LVC", "看板_HVC", "看板_大板小板"):
        for _ in range(pick([0, 2, 5])):
            w, l = pick(DIMS)
            add(table, 資材=pick(["ハードボード", "ハードボード", "IKボード", "ハードボード(大板棚)"]), サイズ=pick([f"{w}×{l}", f"{l}x{w}:10枚"]), 欲=pick(["", "〇"]), 不=pick(["", "〇"]))
    for _ in range(pick([0, 2, 5])):
        add("梱包保護材", 材質=pick([None, "", "5052", "1*,≠1100"]), 調質=pick([None, "", "H*", "≠O"]), 用途コード=pick([None, "", "A,B"]), 板厚下=pick([None, 0, 1.5]), 板厚上=pick([None, 0, 6.0]), 板幅下=pick([None, 900]), 板幅上=pick([None, 1300]), 使用保護材=pick(["松板", "アングル", "ラワン", ""]))
    for _ in range(pick([0, 4, 12])):
        add("松板角材", 品名=pick(["溝切角材", "松板"]), 厚=pick([75, 24]), 幅=pick([75, 120]), 丈min=pick([0, 500, 940]), 丈max=pick([1000, 1700, 3000]), コード=pick([None, "", "K1", "K2"]), 単位=pick([None, "本", "枚"]), 備考=pick([None, "", " 長い "]))
    conn.execute("UPDATE パレット限定条件 SET 取引先名称 = '取引先A'")
    for _ in range(pick([0, 1, 2])):
        w, l = pick(DIMS)
        add("パレット限定条件", 包装仕様NO=pick(SPEC[:5]), 取引先名称=pick(["", "取引先A"]), 納入先名称="", 業界=pick(["", "タイト", "一般"]), パレット幅=pick([w, 0]), パレット丈=l, 有効=1, 並び順=rnd.randrange(50))
    for n in range(pick([1, 12, 30, 60])):
        no, (w, l) = f"R{4000 + n}Q{n % 10}", near(*pick(DIMS))
        box, hot = pick(["", "", "GFS", "GCT,A", "GSS"]), pick(["HOT", "L1", ""])
        size = {"オーダー板厚": pick([1.5, 2.5, 3.0, 9.25, 12.0]), "オーダー板幅": float(w), "オーダー板丈": pick([float(l), 0.0])}
        final = pick([(None, None, None), (1.5, w - 1.0, l + 2.0), (2.0, float(l), float(w))])
        row = dict(ロット番号=pick([no] * 12 + [f"TST{n:04d}"]), 用途コード=pick(["D1A", "T01", "K01", "", "A"]), 用途名=pick(["厚板", "印刷板", ""]), 製造材質=pick(["5052", "1100", "A50", ""]), 製造調質=pick(["H112", "O", "H24", ""]), 製造板厚=pick([1.5, 3.0, 12.0, 0.8123]),
                   製造板幅=pick([float(w), w + 0.5, 0.0]) if n % 9 == 0 else float(w), 製造板丈=float(l), 設計_設備コース=box or pick(["L1,K2", "", "HVC"]), 実績_設備コース=pick(["L1", ""]), BOX最終実績_設備名=hot, BOX最終実績_板厚=final[0], BOX最終実績_板幅=final[1],
                   BOX最終実績_板丈=final[2], BOX最終実績_枚本数=pick([None, 0, 12, 1200]), BOX実績_板厚=final[0], BOX実績_板幅=final[1], BOX実績_板丈=final[2], 品質グレード_表面処理=pick(["S", "T", "A", ""]), 検査番号=pick(["", "K123"]), **size)
        have = {r[1] for r in conn.execute("PRAGMA table_info(仕掛ロット)")}
        add("仕掛ロット", **{k: v for k, v in row.items() if k in have})
        if n % 17 == 3:
            add("仕掛ロット", **{k: v for k, v in row.items() if k in have})
        if box:
            for b in range(pick([0, 1, 3])):
                add("仕掛ロット_2つ目", ロット番号=row["ロット番号"], BOX番号=str(b + 1), BOX設計_設備名=pick(["L1", "GFS", ""]), 板厚=1.5, 板幅=float(w - b), 板丈=float(l), 出どころ=pick(["設計", "実績"]))
        for h in range(pick([0, 1, 1, 2, 4])):
            order = f"J{1000 + n * 3 + h % 3}"
            add("仕掛引当", ロット番号=row["ロット番号"], 受注番号=order, 引当数量=pick([0.0, 100.0, 2500.5, 12.0]), 引当調整NO=pick(["", "0", "3"]), 引当番号=f"{h + 1:02d}", 検査番号=pick(["", "H77"]))
            if not conn.execute("SELECT 1 FROM 仕掛受注 WHERE 受注番号 = ?", (order,)).fetchone():
                add("仕掛受注", 受注番号=order, 納入先名称=pick(["倉庫A", "納入先B", ""]), 包装仕様NO=pick(SPEC), 取引先名称=pick(["取引先A", "取引先B", ""]), 送り先名称=pick(["送り先C", ""]), 納送用コメント=pick(["至急", "", "積み&降ろし<注意>"]), 工場用コメント=pick(["", "工場\n2行"]),
                    VC_表=pick(["", "VC1"]), VC_裏=pick(["", "VC2"]), EX_輸出区分=pick(["", "", "1", "EX"]), 材質_比重=pick([2.68, 2.7, 0.0, None]), 梱包単位_重量=pick([None, 0.0, 500.0, 2000.0]), 梱包単位_枚数=pick([None, 0.0, 20.0, 50.0]))
    for n in range(pick([0, 2, 4])):
        paper = pick([{"title": "切断依頼書", "sheets": ["<p>1枚目</p>", "<p>2枚目</p>"], "setup": {"paper": pick(["A4", "A3", "B5", "はがき"]), "orientation": pick(["portrait", "landscape"]), "margin_mm": pick([10, 3, "12.5", 0]), "extra_css": ".x{}"}}, {"title": "<印>"}, {"sheets": 5}, {"setup": {"margin_mm": "x"}}])
        add("切断依頼", 依頼ID=f"cut{n}", LotNo=f"R{4000 + n}Q{n}", 要約="板 2枚", 送った端末=pick(["PC-1", "PC-9"]), 送った日時=f"2027-01-0{1 + n % 2} 08:00:0{n}", 題名="切断依頼書", 紙面=json.dumps(paper, ensure_ascii=False), 差し替え元=pick(["", "", f"cut{n - 1}"]))
        for m in range(pick([0, 1, 2])):
            add("切断依頼状態", 依頼ID=f"cut{n}", 状態=pick(["受け取った", "切った", "取り消し"]), 端末="PC-9", 側=pick(["倉庫", "現場"]), 日時=f"2027-01-02 09:0{m}:00")
    who = {"ログインID": me[0], "PC名": me[1]}
    for right in pick([["Administrator"], ["Administrator"], ["L-1"], ["作業長", "HVC"], [], ["MODE_MATERIAL", "LVC"], ["mode:material", "mode:field", "作業長"], ["mode:material", "mode:field", "作業長"], ["mode:material", "mode:field"]]):
        add("アクセス権限", 権限=right, 有効=1, 備考="", **who)
    lots = [r[0] for r in conn.execute("SELECT DISTINCT ロット番号 FROM 仕掛ロット")]
    masters = conn.execute("SELECT 業界, 記号, 幅, 丈, コード, 単位 FROM PalletMaster").fetchall()
    from packaging_tool.sqlite_toolkit import now_db_string
    for n, no in enumerate(lots[:12]):
        if n % 3 == 0:
            add("予定ロット", 予定ID=f"plan-{n}", LotNo=no, ライン=pick(["L-1", "HVC", "LVC"]), 状態=pick(["予定", "予定", "作業済み", "取り消し"]), 送った端末="PC-9", 送った人="送り手", 送った日時=now_db_string(), 要約="12枚")
        if masters and n % 2 == 0:
            m = pick(masters)
            hin = pick([f"{m[0]}\u3000{m[1]}\u3000{m[2]}x{m[3]}", f"一般\u3000\u3000{m[2]}x{m[3]}", "一般\u3000\u3000777x1555", "EX", "蓋"])
            add("資材パレット注文管理", 登録日時=now_db_string(), LotNo=no, 品名=hin, 発注コード=pick([m[4], "", "---"]), 単位=pick([m[5], "台", "枚"]), 幅=m[2], 丈=m[3], 発注数=2, 取り消し済=pick(["", "", "1"]), 発注キー=f"key-{n}")


# ------------------------------------------------------------------ 共有フォルダ役
SHARE = "梱包資材マスタ.sqlite3"
FIT = "PalletThresholdMaster.sqlite3"
RULES_FILE = "actualsdashboard_条件表.sqlite3"


def make_share(path: Path, rnd: random.Random, me: tuple[str, str]) -> None:
    """取り込み元のファイル。表の形は手元と同じ物で足りる(読むのは名前の合う列だけ)。表が無い・空の端末も混ぜる"""
    from packaging_tool import db
    conn = sqlite3.connect(path)
    conn.row_factory = sqlite3.Row
    db.apply_schema(conn)
    fill(conn, rnd, me)
    for table in rnd.sample(["ボード使用実績", "予定ロット", "切断依頼", "発注コメント", "パレット在庫引当", "看板置き場", "外注条件", "松板角材", "プロテック条件"], rnd.choice([0, 0, 1, 2])):
        conn.execute(f'DROP TABLE "{table}"')
    conn.commit()
    conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    conn.execute("PRAGMA journal_mode = DELETE")
    conn.close()


RULES = ["見る順番", "番号", "グループ名", "VC優先", "材質", "製造材質"] + [k + t for k in ("板厚", "板幅", "板丈", "単重") for t in ("MIN", "MINより大", "MAX", "MAX未満")]


def make_ledger(conn: sqlite3.Connection, home: Path, rnd: random.Random) -> None:
    """仕掛台帳のファイル(手元の中身から。2つ目は少しだけ違う)。たまに無い"""
    from packaging_tool import config, import_specs
    for folder, chance in (("仕掛", .85), ("仕掛2", .7)):
        for table, specs in import_specs.LOT_IMPORT_SPECS.items():
            if rnd.random() > chance:
                continue
            cols = [s for s in specs if folder == "仕掛" or rnd.random() > .03]
            out = sqlite3.connect(home / folder / config.LOT_DB_FILES[table])
            out.execute("CREATE TABLE 仕掛 (" + ", ".join(f'"{s[1]}"' for s in cols) + ")")
            rows = conn.execute("SELECT " + ", ".join(f'"{s[0]}"' for s in cols) + f' FROM "{table}"').fetchall()
            out.executemany("INSERT INTO 仕掛 VALUES (" + ",".join("?" * len(cols)) + ")", [tuple(r) for r in rows if folder == "仕掛" or rnd.random() > .3])
            out.commit()
            out.close()


def make_rules(path: Path, rnd: random.Random) -> None:
    """条件表(実績ダッシュボードが書くファイル)。無い・壊れている端末も混ぜる"""
    what, pick = rnd.choice(["無い", "壊れ", "表なし", "有", "有", "有", "有", "有"]), rnd.choice
    if what == "無い":
        return
    if what == "壊れ":
        path.write_bytes(b"not a database" * 50)
        return
    conn = sqlite3.connect(path)
    conn.execute("CREATE TABLE 情報 (項目 TEXT, 値 TEXT)")
    if what == "有":
        cols = RULES + ["除外を使う"] + ["除外_" + c for c in RULES[4:]]
        conn.execute(f"CREATE TABLE 条件表 ({', '.join(chr(34) + c + chr(34) for c in cols)})")
        for n in range(pick([0, 2, 5, 9])):
            row = {"見る順番": pick([n + 1, None, "3", 2.7, "x"]), "番号": n + 1, "グループ名": pick(["L-1", "L1ライン", "HVC(厚)", "ＬＶＣ", "SVC", "外注", "", "L-1(薄)(厚)", "HVCライン(a)"]), "VC優先": pick([0, 0, 1]), "除外を使う": pick([0, 0, 1])}
            for head in ("", "除外_"):
                row.update({head + "材質": pick([None, None, "5*", "5052,1100", "A50、1*", " "]), head + "製造材質": pick([None, None, None, "5052", "1*"])})
                for k, values in (("板厚", [1.5, 3, "3.0", 6, 12]), ("板幅", [900, 1000, "1,200", 1300]), ("板丈", [1000, 2000, 3000]), ("単重", [5, 20, 100])):
                    if rnd.random() < .35:
                        row[head + k + pick(["MIN", "MINより大", "MAX", "MAX未満"])] = pick(values)
            conn.execute(f"INSERT INTO 条件表 VALUES ({', '.join('?' * len(cols))})", [row.get(c) for c in cols])
        conn.executemany("INSERT INTO 情報 VALUES (?, ?)", [("寸法の基準", pick(["ｵｰﾀﾞｰ", "製造", ""])), ("除外の寸法の基準", pick(["製造", "オーダー"]))])
    conn.commit()
    conn.close()


def elsewhere(home: Path, rnd: random.Random) -> str:
    """ほかの端末がしたこと・通信の切れ目を、両方の共有に同じように起こす。何をしたか"""
    dirs = [home / who / "共有" for who in ("py", "rs")]
    away = [d.with_name("切断中") for d in dirs]
    if away[0].exists():
        for a, d in zip(away, dirs):
            a.rename(d)
        return "つながった"
    if not (dirs[0] / SHARE).exists():
        return "共有なし"
    if rnd.random() < 0.25:
        for a, d in zip(away, dirs):
            d.rename(a)
        return "切れた"
    what, n, at = rnd.choice(["発注", "確認", "予定", "消す", "権限", "実績", "在庫"]), rnd.randrange(10**6), "2027-01-01 08:00:00"
    size, code, failed = rnd.choice(DIMS), str(rnd.randrange(11111, 11171)), ""
    for d in dirs:
        conn = sqlite3.connect(d / SHARE)
        try:
            if what == "発注":
                conn.execute("INSERT INTO 資材パレット注文管理 (登録日時, LotNo, 品名, 発注コード, 単位, 幅, 丈, 発注数, 送信端末) VALUES (?, ?, ?, ?, '台', ?, ?, 1, 'PC-9')", (at, f"R{4000 + n % 30}Q{n % 10}", "一般", code, *size))
            elif what == "確認":
                conn.execute("UPDATE 資材パレット注文管理 SET 確認済み = 1, 確認日時 = ? WHERE 管理番号 IN (SELECT 管理番号 FROM 資材パレット注文管理 ORDER BY 管理番号 LIMIT 1 OFFSET ?)", (at, n % 5))
            elif what == "予定":
                conn.execute("INSERT INTO 予定ロット (予定ID, LotNo, ライン, 状態, 送った端末, 送った人, 送った日時, 要約) VALUES (?, ?, 'L-1', '予定', 'PC-9', '送り手', datetime('now', 'localtime'), '')", (f"ext-{n}", f"R{4000 + n % 30}Q{n % 10}"))
            elif what == "消す":
                conn.execute("DELETE FROM PalletMaster WHERE 管理番号 % 7 = ?", (n % 7,))
            elif what == "権限":
                conn.execute("UPDATE アクセス権限 SET 有効 = 1 - 有効")
            elif what == "実績":
                conn.execute("UPDATE ボード使用実績 SET 枚数 = 枚数 + 1")
            else:
                conn.execute("UPDATE PalletMaster SET 在庫数 = ? WHERE 管理番号 % 3 = ?", (n % 20, n % 3))
        except sqlite3.Error as exc:
            failed = f"(できず: {exc})"
        conn.commit()
        conn.close()
    return what + failed


CONVERT = {"engine.py": """import json
def read_source(src):
    body = open(src, 'rb').read()[32:].decode('utf-8')
    if body == 'NG':
        raise RuntimeError('どちらの読み取りエンジンも使用できませんでした\\npyodbc: 読めません\\naccess_parser: 作りが違います')
    return json.loads(body), 'access_parser'
""", "writers.py": """import sqlite3
def write_sqlite(tables, out):
    conn = sqlite3.connect(out)
    for name, (cols, rows) in tables.items():
        conn.execute('CREATE TABLE "%s" (%s)' % (name, ', '.join('"%s"' % c for c in cols)))
        conn.executemany('INSERT INTO "%s" VALUES (%s)' % (name, ', '.join('?' * len(cols))), rows)
    conn.commit()
    conn.close()
"""}


def make_sources(folder: Path, seed: int, me: tuple[str, str]) -> None:
    """持ってくる元。共有と少し違う sqlite3 と、Access の頭だけ付けた物(変換は見本の部品で)"""
    rnd = random.Random(seed + 4 * 10**6)
    (folder / "変換").mkdir(parents=True)
    for name, text in CONVERT.items():
        (folder / "変換" / name).write_text(text, "utf-8")
    for n in range(2):
        path = folder / f"元{n}.sqlite3"
        make_share(path, random.Random(seed + 10**6 if n == 0 else seed + 5 * 10**6), me)
        conn = sqlite3.connect(path)
        names = [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")]
        for table in rnd.sample(names, min(len(names), 14)):
            cols = [r[1] for r in conn.execute(f'PRAGMA table_info("{table}")')]
            what = rnd.choice(["消す", "空", "行", "行", "列", "列減", "値", "文字", "無し"])
            try:
                if what == "消す":
                    conn.execute(f'DROP TABLE "{table}"')
                elif what == "空":
                    conn.execute(f'DELETE FROM "{table}"')
                elif what == "行":
                    conn.execute(f'DELETE FROM "{table}" WHERE rowid % 3 = 1')
                elif what == "列":
                    conn.execute(f'ALTER TABLE "{table}" ADD COLUMN "足した列" TEXT')
                    conn.execute(f'UPDATE "{table}" SET "足した列" = rowid')
                elif what == "列減":
                    conn.execute(f'ALTER TABLE "{table}" DROP COLUMN "{rnd.choice(cols[1:] or cols)}"')
                elif what == "値":
                    conn.execute(f'UPDATE "{table}" SET "{cols[-1]}" = NULL')
                elif what == "文字":
                    conn.execute(f'UPDATE "{table}" SET "{cols[-1]}" = ?', (rnd.choice(["繝代Ξ繝?ヨ", "\ufffd\ufffd", "あ", " 5 "]),))
            except sqlite3.Error:
                pass
        conn.execute("CREATE TABLE 新しい表 (番号 INTEGER PRIMARY KEY, 名前 TEXT DEFAULT 'x')")
        conn.execute("CREATE INDEX 新しい索引 ON 新しい表 (名前)")
        conn.executemany("INSERT INTO 新しい表 (名前) VALUES (?)", [("一",), (None,), ("縺ゅ＞",)][:rnd.randrange(4)])
        conn.execute("CREATE TABLE MSysObjects (a)")
        if n:
            conn.execute("ALTER TABLE 新しい表 RENAME TO BOARDMASTER2")
        conn.commit()
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        conn.execute("PRAGMA journal_mode = DELETE")
        names = [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")]
        tables = {t: ([r[1] for r in conn.execute(f'PRAGMA table_info("{t}")')], [list(map(lambda v: v.hex() if isinstance(v, bytes) else v, r)) for r in conn.execute(f'SELECT * FROM "{t}"')]) for t in rnd.sample(names, len(names))}
        conn.close()
        (folder / f"アクセス{n}.accdb").write_bytes(b"\x00\x01\x00\x00Standard ACE DB".ljust(32, b"\x00") + json.dumps(tables, ensure_ascii=False).encode())
    shutil.copy(folder / "元0.sqlite3", folder / "中身違い.mdb")
    (folder / "読めない.accdb").write_bytes(b"\x00\x01\x00\x00Standard Jet DB".ljust(32, b"\x00") + b"NG")
    for name, body in {"空.accdb": b"", "零.accdb": bytes(64), "zip.accdb": b"PK\x03\x04" + bytes(40), "別.mdb": b"\xd0\xcf\x11\xe0" + bytes(40), "字.accdb": b"hello world, this is text", "字.sqlite3": b"hello world, this is text" * 50}.items():
        (folder / name).write_bytes(body)


def make_fit(path: Path, untyped: bool) -> None:
    """共有の閾値マスタ(7表)。`untyped` は Access から変換したときの形(型が無く、数が文字)"""
    from packaging_tool import db, pallet_threshold
    conn = sqlite3.connect(path)
    for table, rows in pallet_threshold.SEED.items() if untyped else ():
        names = list(rows[0])
        cols = ["ID"] + names + [c for c in ("有効", "並び順", "更新日時") if c not in names]
        conn.execute(f'CREATE TABLE "{table}" ({", ".join(cols)})')
        conn.executemany(f'INSERT INTO "{table}" VALUES ({", ".join("?" * len(cols))})', [[str(n), *(str(r[c]) for c in names), "1", "0", "2026/01/01 00:00:00"] for n, r in enumerate(rows, 1)])
    if not untyped:
        full = sqlite3.connect(":memory:")
        db.apply_schema(full)
        for (sql,) in full.execute(f"SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND tbl_name IN ({', '.join('?' * len(pallet_threshold.TABLES))})", list(pallet_threshold.TABLES)):
            conn.execute(sql)
        pallet_threshold.seed(conn)
    conn.commit()
    conn.close()


def old_logs(logs: Path, picks: Path) -> None:
    """前からあるエラー記録と選定ログ(両方の側に同じ物)"""
    from packaging_tool import log_names
    from datetime import date, datetime
    day = datetime(2026, 12, 30, 8, 0, 0)
    for pc, refs in (("PC-1", ["E1", "E2"]), ("PC-9", ["E3", "E4"])):
        rows = [{"ref": r, "at": f"2026/12/30 08:0{n}:00", "level": p, "where": "x.y", "message": f"札{'AB'[n]} {pc}\n2行目", "detail": "詳しく" * n, "operation": [{"id": "abc123", "method": "POST", "path": "/api/x", "page": "/lot", "input": "{}"}, {"client": True, "page": "/log"}][n],
                 "recent": ["a", "b"], "pc": pc, "login": "tester", "version": "4.0.0", **({} if n else {"kind": "断った操作"})} for n, (r, p) in enumerate(zip(refs, ("WARNING", "ERROR")))]
        (logs / log_names.error_log(day, pc)).write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows) + "{こわれた\n", "utf-8")
        (logs / log_names.day_log(date(2026, 12, 30), pc)).write_text("2026/12/30 08:00:00 | a | INFO | [abc123] 一\n2026/12/30 08:00:01 | a | INFO | [zzz] 二\n2026/12/30 08:00:02 | a | INFO | [abc123] 三\n", "utf-8")
        for f in logs.glob("*.*"):                                 # Windows で書いた記録は改行が CRLF
            f.write_bytes(f.read_bytes().replace(b"\r\n", b"\n").replace(b"\n", b"\r\n"))
    picks.mkdir(parents=True, exist_ok=True)
    line = lambda text, **k: json.dumps({"at": "2026-12-31 09:00:00", "login_id": "tester", "pc_name": "PC-1", "text": text, "emphasis": False, "area": "ボード", **k}, ensure_ascii=False) + "\n"   # noqa: E731
    (picks / "2026-12-31.jsonl").write_text(line("  × 除外: 幅") + line("PASS1 で決めた", emphasis=True) + "こわれ\n" + line("未取り込みです", login_id="", area=None) + line("幅が範囲外"), "utf-8")
    (picks / "2026-12-30.jsonl").write_text("", "utf-8")
    (picks / "x.jsonl").write_text("{}", "utf-8")


class Now:
    """背景の仕事を、その場で済ませるスレッド(順を決めて比べるため)"""

    def __init__(self, target=None, args=(), kwargs=None, **_k):
        self.go = lambda: target(*args, **(kwargs or {}))

    def start(self):
        self.go()


# ------------------------------------------------------------------ 2つの相手
class Flask:
    def __init__(self, mode: str):
        from packaging_tool import spec_sheet

        class Quiet:
            def __getattr__(self, _name):
                return lambda *_a, **_k: None
        spec_sheet.get_fetcher = lambda: Quiet()
        from types import SimpleNamespace
        from packaging_tool import distribution, fit_setting, import_specs, jobs, lot_plans, nippou_done, sync_writeback, user_log
        fit_setting.threading = lot_plans.threading = sync_writeback.threading = nippou_done.threading = jobs.threading = SimpleNamespace(Thread=Now, Lock=__import__("threading").Lock, RLock=__import__("threading").RLock)

        class InOrder(frozenset):
            """並びが毎回変わらないように"""
            __iter__ = lambda self: iter(sorted(frozenset.__iter__(self)))                      # noqa: E731
        import_specs.OPTIONAL_TABLES = InOrder(import_specs.OPTIONAL_TABLES)
        distribution.MAP_KEYS = InOrder(distribution.MAP_KEYS)
        from app import create_app
        self.app = create_app(mode, token=TOKEN, port=8713)
        self.app.config.update(TESTING=False, PROPAGATE_EXCEPTIONS=False, READY=True)
        self.client = self.app.test_client()
        user_log.keep_on_disk()

    def send(self, method: str, path: str, query: str, body):
        headers = {"X-Tool-Token": TOKEN, **({"X-Screen-Id": "s1"} if path in KNOWN else {})}
        kw = {} if body is None else {"data": body, "content_type": "application/octet-stream"} if isinstance(body, bytes) else {"data": json.dumps(body), "content_type": "application/json"}
        r = self.client.open(quote(path) + ("?" + query if query else ""), method=method, headers=headers, base_url="http://127.0.0.1:8713", **kw)
        return r.status_code, r.headers.get("Content-Type", ""), r.get_data().decode("utf-8", "replace")


    def inner(self, what: str, now: float):
        """画面からは頼めないこと(起動・見張り・終わり)"""
        from app.routes.health import _running_jobs, unsaved_edits
        from packaging_tool import remote_stop, stop_keep
        w = remote_stop.get()
        if what == "watch":
            remote_stop.reset()
            remote_stop._watcher = remote_stop.Watcher(lambda: None, lambda: {**unsaved_edits(), **stop_keep.pending_orders_left()}, _running_jobs, kind="browser", mode="field", before_force=stop_keep.save_unsaved, on_leave=stop_keep.save_orders)
            return None
        if what == "tick":
            if w is None:
                return False
            was, w._clock = w._stop_called, lambda: now
            w.tick()
            w._clock = time.time
            return w._stop_called and not was
        if what == "restore":
            from packaging_tool import layout_session, pallet_map_session, work_context
            layout_session.reset_session(), pallet_map_session.reset_session()
            if work_context._context is not None:
                work_context._context.set_pending_orders([])
                work_context._context.pending_restored = False
        return {"leave": remote_stop.leave, "block": remote_stop.startup_block, "stop_bat": remote_stop.stop_bat_refusal, "save": stop_keep.save_unsaved, "restore": stop_keep.restore}[what]()


class Rust:
    def __init__(self, exe: Path, conf: dict, home: Path):
        self.home, self.ids = home, {}
        self.log = open(home / "rust.log", "w", encoding="utf-8")                                # noqa: SIM115
        self.p = subprocess.Popen([str(exe), json.dumps(conf)], env={k: self.mine(v) for k, v in os.environ.items()}, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log, text=True, encoding="utf-8")

    def mine(self, text: str) -> str:
        """Python の側の置き場所と見本の番号を、Rust の側の物に"""
        for theirs, ours in self.ids.items():
            text = text.replace(theirs, ours)
        return side(text, "rs")

    def send(self, method: str, path: str, query: str, body):
        headers, raw = {"Host": "127.0.0.1:8713", "X-Tool-Token": TOKEN, **({"X-Screen-Id": "s1"} if path in KNOWN else {})}, isinstance(body, bytes)
        if body is not None:
            headers["Content-Type"] = "application/octet-stream" if raw else "application/json"
        text = base64.b64encode(body).decode() if raw else "" if body is None else self.mine(json.dumps(body))
        return self.ask({"method": method, "path": path, "query": self.mine(query), "headers": headers, "body": text, "raw": raw})

    def inner(self, what: str, now: float):
        return json.loads(self.ask({"do": what, "now": now})[2])

    def ask(self, what: dict):
        self.p.stdin.write(json.dumps(what) + "\n")
        self.p.stdin.flush()
        line = self.p.stdout.readline()
        if not line:
            raise RuntimeError("Rust の側が止まりました: " + Path(self.log.name).read_text("utf-8")[-2000:])
        r = json.loads(line)
        kind = next((v for k, v in r["headers"] if k.lower() == "content-type"), "")
        return r["status"], kind, r["body"]


# ------------------------------------------------------------------ 要求を作る
class Player:
    """直前の答えを見て、次の要求を決める"""

    def __init__(self, rnd: random.Random, conn: sqlite3.Connection):
        self.rnd, self.state, self.list = rnd, {}, {}
        q = lambda s: [r[0] for r in conn.execute(s)]                                           # noqa: E731
        self.lots = q("SELECT DISTINCT ロット番号 FROM 仕掛ロット") or ["R4000Q0"]
        self.plans = q("SELECT 予定ID FROM 予定ロット") + ["無い予定"]
        self.masters = conn.execute("SELECT 管理番号, 幅, 丈, 記号, コード, 単位 FROM PalletMaster").fetchall()
        self.boards = conn.execute("SELECT DISTINCT ボード幅, ボード丈, ボードタイプ FROM BoardMaster WHERE ボードタイプ <> '拠点'").fetchall()
        self.queue: list = []
        self.orders: list = []
        self.cuts: list = q("SELECT 依頼ID FROM 切断依頼")
        self.drafts: list = []
        self.maps: dict = {}
        self.in_small = False
        self.start, self.tables, self.source = int(time.time()) + .25, [], ""
        self.plan, self.groups, self.notes, self.page = "nai", [], {}, {}
        self.bases = q("SELECT DISTINCT データラベル FROM BoardMaster WHERE データラベル LIKE '拠点%'")

    def saw(self, path: str, text: str) -> None:
        if path == "/warehouse":
            got = re.search(r'id="drafts" data-orders="(.*?)">', text, re.S)
            self.drafts = json.loads(html.unescape(got[1])) if got else []
        try:
            v = json.loads(text)
        except ValueError:
            return
        if path.startswith("/api/settings/table-") and isinstance(v, dict):
            got = v.get("plan") if isinstance(v.get("plan"), dict) else v
            self.tables, self.source = got.get("tables", self.tables), got.get("source") or v.get("path") or self.source
            return
        if isinstance(v, dict):
            self.plan = (v.get("plan") or {}).get("id", self.plan) if isinstance(v.get("plan"), dict) else self.plan
            self.groups = [((v["width"], v["length"]), g) for g in v["groups"]] if v.get("groups") and "width" in v else self.groups
            for s in (v.get("sheets") or []) if path.startswith("/api/memo") else []:
                self.notes[s["id"]] = self.notes.get(s["id"], 0)
            for s in [v.get("sheet") or v] if path.startswith("/api/memo") else []:
                if "id" in s and "rev" in s:
                    self.notes[s["id"]] = s["rev"]
            if path.startswith("/api/master") and v.get("page"):
                self.page = v
        if isinstance(v, dict) and "boards" in v and "rows" in v:
            self.state = v
        if isinstance(v, dict) and "headers" in v:
            self.list = v
        if isinstance(v, dict) and "copy_column" in v:
            self.orders = v["rows"]
        if isinstance(v, dict) and isinstance(v.get("items"), list) and path.startswith("/api/cut-requests"):
            self.cuts = [i["request_id"] for i in v["items"] if "request_id" in i] or self.cuts
        if isinstance(v, dict) and "shelves" in v:
            self.maps["layout"] = v
        if isinstance(v, dict) and isinstance(v.get("map"), dict):
            self.maps["inventory"] = v["map"]
            self.found = v.get("rows") or []

    def size(self) -> tuple:
        p = self.rnd.choice
        w, l = p(DIMS)
        return p([(w, l), (w - 20, l - 30), (str(w), str(l)), (f" {w} ", ""), ("", ""), ("abc", l), ("１０００", "2000"), (-5, 0), (w + 0.5, l)])

    def row(self) -> dict:
        p = self.rnd.choice
        if self.state.get("rows") and self.rnd.random() < .7:
            r = p(self.state["rows"])
            return {k: r[k] for k in ("width", "length", "symbol", "id", "code", "unit")}
        if not self.masters:
            return {"width": 1000, "length": 2000, "symbol": "", "id": 1}
        m = p(self.masters)
        b = {"width": m[1], "length": m[2], "symbol": m[3] or "", "id": m[0], "code": m[4] or "", "unit": m[5]}
        if self.rnd.random() < .15:
            b.update(p([{"id": 99999}, {"id": None}, {"width": "x"}, {"symbol": "無い"}, {"code": ""}]))
        return b

    def next(self) -> tuple:
        if self.queue:
            q = self.queue.pop(0)
            return q() if callable(q) else q
        r, p = self.rnd.random(), self.rnd.choice
        if self.rnd.random() < (.8 if os.environ.get("SCREEN_ONLY") in ("stop", "bring") else .1):
            return self.stop(p) if (os.environ.get("SCREEN_ONLY") or p(["stop", "bring"])) == "stop" else self.bring(p)
        if self.rnd.random() < .25:
            return self.warehouse(p)
        if self.rnd.random() < (.9 if os.environ.get("SCREEN_ONLY") == "settings" else .2):
            return self.settings(p)
        if self.rnd.random() < (.9 if os.environ.get("SCREEN_ONLY") == "small" else .2):
            return self.small(p)
        if r > .55:
            return self.shelves(p) if r < .78 else self.stock(p)
        return self.lot(p) if r < .17 else self.select(p)

    def figure(self, p, root: str, names: list) -> list:
        """図の手直し(棚検索・簡易在庫に共通)。root は「…/」まで"""
        post = lambda path, **b: ("POST", root + path, "", b)                                   # noqa: E731
        name, near = p(names + ["無い棚"]), lambda: p([0, 12.34, 100, 250.55, 399, -50, 9999, "77", None, "x", True])   # noqa: E731
        some = [p(names) for _ in range(p([1, 2, 3, 4]))]
        picture = p(["data:image/png;base64,aGVsbG8=", "", "data:image/webp;base64,@@@", "data:text/html;base64,aGVsbG8=", None])
        return [lambda: post("edit", on=p([True, True, False])), lambda: post("edit", on=p([True, True, False])), lambda: post("move", name=name, x=near(), y=near()), lambda: post("move", name=name, x=p([5, 130.5, 260]), y=p([5, 130.5, 260])),
                lambda: post("resize", name=name, w=p([18, 30.5, 4, 900, None]), h=p([18, 40, "22", 0])), lambda: post("arrange", names=p([some, some, some, some[:1], "x", [1, 2]]), op=p(["left", "right", "top", "bottom", "hcenter", "vcenter", "hspace", "vspace", "same_size", "same_w", "same_h", "x"])),
                lambda: post("background", image=picture), lambda: post("background/place", x=near(), y=near(), scale=p([1, 0.5, 2.34567, 99, 0, "1.5", None])), lambda: post("add", name=p(["新しい棚", " 棚X ", "", name])), lambda: post("remove", name=p([name, "新しい棚", "棚X"])),
                lambda: post("save"), lambda: post("save"), lambda: post("reset")]

    def drawing(self, p, root: str, names: list) -> tuple:
        """続けて手直しして、保存・終わり・モードの切り替えのどれかで締める"""
        acts = self.figure(p, root, names)
        if self.rnd.random() < .4:
            return p(acts)()
        end = p([[("POST", root + "save", "", {})], [("POST", root + "edit", "", {"on": False})], [("POST", "/api/mode", "", {"mode": "material"}), ("GET", "/inventory", "", None), ("POST", "/api/mode", "", {"mode": "field"})], []])
        self.queue = [p(acts[2:])() for _ in range(p([2, 4, 7]))] + end + [("GET", "/layout" if "layout" in root else "/inventory", "", None)]
        return ("POST", root + "edit", "", {"on": True})

    def shelves(self, p) -> tuple:
        v, (w, l) = self.maps.get("layout", {}), self.size()
        names = [s["name"] for s in v.get("shelves", [])] or ["lblItem1", "lblItem2"]
        bases = [b["name"] for b in v.get("bases", [])] + list(v.get("base_points", [])) + ["L-1", "HVC", "LVC", "無い拠点"]
        post = lambda path, **b: ("POST", "/api/layout/" + path, "", b)                         # noqa: E731
        see = [lambda: ("GET", "/layout", "", None), lambda: ("GET", "/api/layout/state", "", None), lambda: ("GET", "/api/layout/map/background", "", None), lambda: post("search", width=w, length=l), lambda: post("search", width=p([str(b[0]) for b in self.boards] or ["1000"]), length=""),
               lambda: post("search", width="", length=p(["1000", "500", "3050"])), lambda: post("from-selection"), lambda: post("select", name=p(names + ["無い棚"])), lambda: post("base-point", name=p(bases))]
        if self.rnd.random() < .12:
            base = p(["大板", "拠点 大板", "ＳＨ", "L-1", "", "あ,い", "L1", "L2"])
            self.queue = [post("base/add", name=base), post("save"), ("GET", "/layout", "", None), post("base-point", name=p(["大板", base])), post("search", width="1000", length=""), post("remove", name=p(["大板", base, p(bases)])), post("base-point", name="L-1"), post("remove", name=p(["大板", base, p(bases)])), post("edit", on=False)]
            if self.rnd.random() < .8:
                self.queue.insert(0, post("edit", on=True))
            return ("POST", "/api/selection/auth", "", {"password": os.environ["PACKAGING_TOOL_ADMIN_PASSWORD"]})
        return p(see if self.rnd.random() < .5 else [lambda: self.drawing(p, "/api/layout/", names)])()

    def stock(self, p) -> tuple:
        v, (w, l) = self.maps.get("inventory", {}), self.size()
        names = [s["name"] for s in v.get("positions", [])] or ["A1", "A2"]
        get = lambda path, **q: ("GET", path, urlencode(q), None)                               # noqa: E731
        row = p(self.found) if getattr(self, "found", None) else None
        m = p(self.masters) if self.masters else (1, 1000, 2000, "", "", "")
        size = {"width": row["幅"], "length": row["丈"], "position": row["位置"]} if row and self.rnd.random() < .8 else {"width": p([m[1], w]), "length": p([m[2], l]), "position": p(["A1", "L-1", " A1 ", "B2", "", "a1"])}
        qty = p([1, 1, 2, 3, 10, "2", 0, -1, "x", None, 1.7])
        see = [lambda: get("/inventory"), lambda: get("/api/inventory/search", w=m[1], l=m[2], mode=p(["exact", "range"])), lambda: get("/api/inventory/search", w=m[1], l=m[2], mode="range"), lambda: get("/api/inventory/search", w=w, l=l), lambda: get("/api/inventory/position/" + p(["A1", "L-1", "l-1", "無い"])),
               lambda: get("/api/inventory/position/" + p(["A1", "L-1"])), lambda: get("/api/inventory/choices"), lambda: get("/api/inventory/map/background"),
               lambda: ("POST", "/api/inventory/receive", "", {**size, "qty": qty, "symbol": p(["", "C1", "新記号"]), "industry": p(["", "一般", "5×10"]), "unit": p(["", "台"]), "note": p(["", "覚え", "改\n行"])}), lambda: ("POST", "/api/inventory/issue", "", {**size, "qty": qty}), lambda: ("POST", "/api/inventory/issue", "", {**size, "qty": 1})]
        return p(see if self.rnd.random() < .65 else [lambda: self.drawing(p, "/api/inventory/map/", names)])()

    def warehouse(self, p) -> tuple:
        get, post = (lambda path, **q: ("GET", path, urlencode(q), None)), (lambda path, **b: ("POST", path, "", b))
        no, r = p(self.lots), self.rnd.random()
        if r < .3:                                                                               # 資材選択 → 下書き → 送る
            row = self.row()
            look = [] if self.rnd.random() < .15 else [get(f"/api/lot/{no}")]
            self.queue = look + [post("/api/selection/pallet/pick", **row), post("/api/selection/send"), get("/warehouse"), lambda: post("/api/warehouse/stock/plan", qty=p([1, "2", 50, "5"])), lambda: self.send(p, no), get("/warehouse")]
            if self.rnd.random() < .5:
                self.queue.append(lambda: self.send(p, no))
            return self.queue.pop(0)
        if r < .4:                                                                               # 切断依頼の一まわり
            self.queue = [post("/api/mode", mode="field"), ("POST", "/api/selection/report/cut-request/send", "", {"again": True}), get("/api/cut-requests"), lambda: get("/report/cut-sent/" + self.cut(p), t=TOKEN), post("/api/mode", mode=p(["material", "field"])), get("/warehouse"), lambda: get("/report/cut-sent/" + self.cut(p), t=TOKEN),
                          lambda: post("/api/cut-requests/cut", id=self.cut(p)), lambda: post("/api/cut-requests/cancel", id=self.cut(p)), get("/api/cut-requests"), post("/api/mode", mode="field"), lambda: post("/api/cut-requests/cancel", id=self.cut(p)), get("/warehouse")]
            return get(f"/api/lot/{no}")
        if r < .5:
            line = p(["L-1", "HVC", "LVC", "L1", "", "無い"])
            self.queue = [post("/api/warehouse/lot-plan", lot_no=no, line=line), get("/api/warehouse/lot-plan", lot_no=no), post("/api/warehouse/lot-plan", lot_no=p([no, ""]), line=p([line, "HVC"])), post("/api/warehouse/lot-plan/cancel", lot_no=no), get("/warehouse")]
            return get("/api/warehouse/lot-plan", lot_no=no)
        if r < .6:
            go = post("/api/mode", mode="material")
            ids = lambda: [o["mgr_no"] for o in self.orders] or [1, 2]  # noqa: E731
            self.queue = [get("/api/warehouse/orders"), lambda: post("/api/warehouse/confirm", mgr_no=p(ids())), lambda: post("/api/warehouse/comment", mgr_no=p(ids()), text="届きました"), lambda: post("/api/warehouse/unconfirm", mgr_no=p(ids())), get("/warehouse"), post("/api/mode", mode="field")]
            return go
        ids = [o["mgr_no"] for o in self.orders] + [1, 2, 9999, "x"]
        return p([lambda: get("/warehouse"), lambda: get("/warehouse"), lambda: self.send(p, no), lambda: self.send(p, no), lambda: get("/api/warehouse/orders", q=p(["", "R40", "一般"]), period=p(["", "today", "week", "month", "x"]), cancelled=p(["", "1"]), only_if_changed=p(["", "1"])), lambda: post("/api/warehouse/refresh"),
                  lambda: get("/api/warehouse/same-lot", lot_no=no), lambda: post("/api/warehouse/stock/plan", qty=p([1, "2", 50, "x", None, 1.5, "1.0"])), lambda: post("/api/warehouse/drafts/discard"), lambda: post("/api/warehouse/cancel", mgr_no=p(ids)), lambda: post("/api/warehouse/confirm", mgr_no=p(ids)),
                  lambda: get("/api/warehouse/comments", mgr_no=p(ids)), lambda: post("/api/warehouse/comment", mgr_no=p(ids), text=p(["急ぎます", "", "あ" * 300])), lambda: post("/api/warehouse/comments/read-all"), lambda: get("/api/warehouse/lot-plan"), lambda: get("/api/cut-requests")])()

    def cut(self, p) -> str:
        return p(self.cuts[:2] + ["無い依頼"]) if self.cuts else "無い依頼"

    def send(self, p, no: str) -> tuple:
        """下書きの行(無ければ手で打った1行)を、そのまま・崩して・在庫を引いて送る"""
        rnd, body = self.rnd, {}
        keys = ("lot_no", "hinmei", "hatchu_code", "tani", "zaisitu", "choshitu", "atu", "haba", "take", "yoto_code", "nounyusaki", "hatchu_suu", "is_ex_order")
        rows = [{k: d[k] for k in keys if k in d} for d in self.drafts]
        if rows and rnd.random() < .85:
            body["from_draft"] = True
        else:
            rows = [{"lot_no": no, "hinmei": "手打ち", "hatchu_code": "11111", "tani": "台", "hatchu_suu": "2", "atu": "1.5", "haba": "1000", "take": "", "nounyusaki": p(["", "倉庫A"])} for _ in range(p([1, 1, 2]))]
        for r in rows:
            if str(r.get("hatchu_suu") or "") in ("", "0"):
                r["hatchu_suu"] = p(["3", "5"])
        if rnd.random() < .2:
            p(rows).update(p([{"lot_no": ""}, {"lot_no": "X1"}, {"hatchu_suu": "あ"}, {"hatchu_code": ""}, {"hatchu_code": "99999"}, {"hinmei": " "}, {"atu": "x"}, {"is_ex_order": True, "hatchu_suu": "", "hatchu_code": "", "tani": ""}, {"hatchu_suu": "1.5"}]))
        block = (self.drafts[0].get("orders") or {}) if self.drafts else {}
        if block and rnd.random() < .6:
            every = [i["order_no"] for i in block["items"]]
            body["orders"] = p([every, every[:1], every[1:], [], ["J9999"]])
        if rnd.random() < .5:
            body["confirm_duplicate"] = True
        if rnd.random() < .4:
            body["comment"] = p(["朝までに", " ", "長" * 600])
        stock = (self.drafts[0].get("stock") or {}) if self.drafts else {}
        if (stock and rnd.random() < .7) or rnd.random() < .05:
            n = p([1, stock.get("total", 2), stock.get("total", 2) + 3])
            body["use_stock"] = n
            rows[0]["hatchu_suu"] = p(["0", "2", "5"])
        return ("POST", "/api/warehouse/send", "", {**body, **({"rows": rows} if len(rows) > 1 or rnd.random() < .7 else rows[0])})

    def settings(self, p) -> tuple:
        home, word = self.home, os.environ["PACKAGING_TOOL_ADMIN_PASSWORD"]
        get, post = (lambda path, /, **q: ("GET", path, urlencode(q), None)), (lambda path, /, **b: ("POST", "/api/settings/" + path, "", b))
        share, pw = str(home / "py" / "共有"), p([{"password": word}, {"password": word}, {"password": "ちがう"}, {}])
        places = ["", share, str(home / "仕掛"), str(home / "仕掛2"), "相対/置き場", str(home / "無い"), None, 5]
        test = p(["TST0001", "tst0002", "TST0009", p(self.lots)])
        kinds = [
            lambda: get("/settings", tab=p(["", "status", "logs", "x"])), lambda: get("/settings"), lambda: get("/api/settings/state"), lambda: get("/api/settings/state", fresh="1"),
            lambda: post("save", **{p(["lot_dir2", "lot_dir2", "ls4_dir", "nippou_dir", "kanban_dir", "threshold_dir", "master_dir"]): p(places)}, **pw), lambda: post("save", lot_dir=str(home / "仕掛"), lot_dir2=str(home / "仕掛2"), password=word),
            lambda: post("save", master_dir=share, kanban_dir=share, threshold_dir=share, nippou_dir=share, password=word), lambda: post("save", position=p(["HVC", "L-1", "無い拠点", "", None])),
            lambda: post("save", auto_import=p([True, False, 0, "x"]), order_csv_dir=p(["", "出力", share])), lambda: post("save", spec_sheet_url=p(["", "http://example.invalid/a?no={no}", "ftp://x", " http://example.invalid/ "])),
            lambda: post("save", lot_files2=p([{"仕掛ロット": "別.sqlite3"}, {"仕掛ロット": "a/b"}, {"無い表": "x"}, [1], None, {"LS4LOT": "L.sqlite3"}, {"仕掛引当": None}, {}]), **pw), lambda: post("save", ls4_name=p(["", "L2.sqlite3", "a:b"]), **pw),
            lambda: post("admin-auth", password=p([word, word, "ちがう", None])), lambda: post("admin-password", current=p([word, "x"]), new=p(["abc", "abcd", word]), confirm="abcd"), lambda: post("admin-password", reset=True, current=p(["abcd", word])),
            lambda: post("distribution/export", items=p([["master_db_dir", "position", "spec_sheet_url", "auto_import_on_start"], ["admin_password"], [], ["無い"], "x"]), maps=p([[], ["floor_plan"], ["floor_plan", "pallet_map"], ["x"], [1]]), **pw),
            lambda: post("distribution/" + p(["remove", "reapply", "reapply", "x"]), **pw), lambda: post("lot-filter/delete", name=p(["板だけ", "あ", "無い", ""])), lambda: post("board-usage/export", dir=p(["", None, 5, str(home / "py" / "別の出力")])),
            lambda: post("import", target=p(["all", "master", "lot", "x"])), lambda: post("import"), lambda: post("write-back"), lambda: post("recompute"), lambda: post("dedupe"),
            lambda: get("/report/import-diag", t=TOKEN), lambda: post("import-diag/save"), lambda: get("/api/fs/list", path=p(["", share, str(home / "仕掛"), str(home / "仕掛" / "SIKALOT.sqlite3"), str(home / "無い"), "config", "相対"]), access=p(["", "1"])),
            lambda: ("POST", "/api/client-store", "", p([{"set": {"pt.draft.a": "1", "x": "2"}, "delete": ["pt.draft.b"]}, {"set": {"pt.draft.a": "9", "pt.draft.b": 5}, "only_missing": True}, {}])),
            lambda: get("/api/settings/work-lines"), lambda: post("work-lines/test", lot_no=p(self.lots + ["", "無い", None])), lambda: get("/api/settings/nippou-done"), lambda: post("nippou-done"),
            lambda: get("/api/settings/test-lots"), lambda: post("test-lots", preset=p(["normal", "bare", "protec_1216", "x", None]), values=p([{}, None, {"width": "1219", "thickness": "あ"}, {"length": "2438", "customer": None}])), lambda: post("test-lots", preset=p(["bare", "normal"])),
            lambda: post(f"test-lots/{test}/delete"), lambda: post(f"test-lots/{test}/open"), lambda: post("test-lots/check", lot_no=p(["", "", "TST0001", None])),
        ]
        return p(kinds)()

    def small(self, p) -> tuple:
        """選定ログ・エラー記録・マスタ管理・パレット適合設定・メモ・説明書"""
        if not self.in_small:
            self.in_small = True
            if self.rnd.random() < .7:                                                          # 直せる状態から
                self.queue = [("POST", "/api/mode", "", {"mode": "material"}), ("POST", "/api/settings/admin-auth", "", {"password": "test-pass"}), ("GET", "/api/master/browse", "", None)]
        return p([self.log, self.trace, self.master, self.master, self.master, self.fit, self.fit, self.fit, self.memo, self.memo, self.memo, self.paper])(p)

    def paper(self, p) -> tuple:
        return p([("GET", "/manual", "", None), ("GET", "/__catalog", "", None), ("POST", "/api/settings/admin-auth", "", {"password": "test-pass"}), ("POST", "/api/mode", "", {"mode": p(["field", "material"])})])

    def log(self, p) -> tuple:
        days = ["2026-12-30", "2026-12-31", "2026-13-99", "x", "2020-01-01"]
        return p([("GET", "/log", "", None), ("GET", "/api/log", p(["", "since=0", "since=3", "since=x", "since=-5", "since=99999", "since=40"]), None), ("GET", "/api/log/days", "", None), ("GET", "/api/log/day/" + p(days), "", None),
                  ("GET", "/api/log/day/" + time.strftime("%Y-%m-%d"), "", None), ("POST", "/api/log/clear", "", {})])

    def trace(self, p) -> tuple:
        home = self.home / "py"
        return p([("GET", "/api/trace/state", "", None), ("GET", "/api/trace/errors", urlencode({"q": p(["札", "札A", "PC-9 ", "ほか札", "無い札"]), **p([{}, {"everyone": "1"}])}), None), ("GET", "/api/trace/errors/" + p(["E1", "E2", "E3", "E4", "無い"]), "", None),
                  ("POST", "/api/trace/log-dir", "", {"path": p(["", str(home / "別のログ"), "相対", str(home / "無い" / "先"), 5]), "password": p(["test-pass", "test-pass", "x"])}),
                  ("POST", "/api/client-error", "", {"message": p(["落ちた", "", None]), "page": "/lot", "source": "a.js", "line": p([3, 0, None, "7"]), "column": p([1, None]), "stack": "x\ny"})])

    def master(self, p) -> tuple:
        page, text = self.page.get("page") or {}, lambda: p(["", "1", "12", "1219", "あ", "9x", None, 5, "3.5"])                # noqa: E731
        tables = ["PalletMaster", "BoardMaster", "プロテック条件", "看板置き場", "パレット限定条件", "外注条件", "外注条件明細", "アクセス権限", "PalletSymbolMaster", "PalletHabaThreshold", "発注コメント", "梱包保護材", "", "無い表"]
        table = p([self.page.get("table") or "BoardMaster"] * 3 + [t["table"] for t in self.page.get("tables", [])][:40] + tables)
        sort = {"q": p(["", "", "1", "あ"]), "sort": p(["", "", "ボード幅", "無い列", "管理番号"]), "sort_dir": p(["asc", "desc", "x"])}
        if self.rnd.random() < .3 or not page:
            return ("GET", "/api/master/browse", urlencode({"table": table, **p([{}, sort]), **p([{}, {}, {"dup": "1"}])}), None)
        rows, names = page.get("rows") or [], [c["name"] for c in self.page.get("columns") or []] or ["列"]
        table = self.page["table"] if self.rnd.random() < .85 else table
        row = p(rows) if rows else {}
        key = p([row.get("__行"), row.get("__行"), row.get("__行"), 99999, None, "x"])
        values = {n: text() for n in names if self.rnd.random() < .4} or {names[0]: text()}
        was = p([{}, {"was": {k: v for k, v in row.items() if k != "__行"}}, {"was": {**{k: v for k, v in row.items() if k != "__行"}, names[0]: "ずれ"}}, {"was": "x"}])
        do = lambda what, **b: ("POST", "/api/master/" + what, "", {"table": table, **b, **p([{}, sort])})                     # noqa: E731
        return p([lambda: do("row/save", key=key, values=values, **was)] * 3 + [lambda: do("row/add", values=p([values, values, {}, None]))] * 2 + [
            lambda: do("row/delete", key=key, **was), lambda: do("table/create"), lambda: do("table/rebuild"), lambda: do("table/drop", confirm=p([table, "", "x"])), lambda: do("column/add", name=p(["足した列", "足2", names[0], "", "a]b", None]), kind=p(["text", "int", "real", "x"]), initial=p(["", "1", "あ"])),
            lambda: do("column/add", name="足3"), lambda: ("GET", "/api/master/access", urlencode({"table": table}), None), lambda: ("POST", "/api/settings/admin-auth", "", {"password": "test-pass"}), lambda: ("POST", "/api/mode", "", {"mode": "material"})])()

    def fit(self, p) -> tuple:
        do = lambda what, **b: ("POST", "/api/pallet-fit/" + what, "", b)                                                        # noqa: E731
        if self.masters and self.rnd.random() < .4:
            m = p(self.masters)
            self.queue += [lambda: self.fit_plan(p, do), lambda: p([do("check", plan_id=self.plan, width=m[1], length=m[2]), ("GET", "/pallet-fit", "", None)]), lambda: do("apply", plan_id=self.plan), lambda: p([do("apply", plan_id=self.plan), ("GET", "/api/pallet-fit/state", "", None)])]
            return do("find", width=m[1], length=m[2])
        return self.fit_plan(p, do) if self.rnd.random() < .4 else p([("GET", "/api/pallet-fit/history", "", None), ("GET", "/api/pallet-fit/state", "", None), ("GET", "/pallet-fit", p(["", "w=1219&l=2438", "w=<b>"]), None), do("undo", log_no=p([1, 1, 2, 3, "1", None, 99])), do("apply", plan_id=self.plan),
                                                                      do("check", plan_id=self.plan, width=p([1219, 1000, "x"]), length=p([2438, 2000])), do("find", width=p([1219, "x", 0]), length=2438), ("POST", "/api/settings/admin-auth", "", {"password": "test-pass"}), ("POST", "/api/mode", "", {"mode": "material"})])

    def fit_plan(self, p, do) -> tuple:
        (w, l), g = p(self.groups) if self.groups else (p(DIMS), {})
        group = p([g.get("key", "一般|")] * 9 + ["無い|"])
        near = lambda v: [v - p([20, 44, 50]), v - p([5, 10, 15, -5])]                                                          # noqa: E731
        try:
            (wa, wb), (la, lb) = near(int(w)), near(int(l))
        except (TypeError, ValueError):
            (wa, wb), (la, lb) = (900, 980), (1900, 1985)
        fit = lambda: do("plan", width=w, length=l, group=group, w_min=wa, w_max=wb, l_min=la, l_max=lb, **p([{}, {}, {"option": p(["split", "edit", "add_symbol", "x"])}]))              # noqa: E731
        size = lambda: do("plan", kind="size", width=w, length=l, group=group, new_width=p([1045, 1219, "x", int(w or 0) + 10]), new_length=p([3160, 2010]), stock=p(["keep", "move"]), limit=p(["move", "keep"]), **p([{}, {"codes": {"11111": "99999"}}, {"merge": True}]))   # noqa: E731
        return p([fit, fit, size])()

    def memo(self, p) -> tuple:
        n = p(list(self.notes) + [999]) if self.notes else 1
        rev, at = self.notes.get(n, 0), lambda: p([0, 1, 2, 3, 99, 25, -1, "2", "x"])                                            # noqa: E731
        cell = lambda: {"r": p([0, 1, 2, 5, 99, 100]), "c": p([0, 1, 2, 25, 26]), "v": p(["", "あ", "12", "=A1", "x\ny", None, 5]), **p([{}, {}, {"f": {"b": 1, "color": "#ff0000", "zz": 1}}, {"f": {}}])}   # noqa: E731
        op = lambda: p([{"op": "cells", "cells": [cell() for _ in range(p([0, 1, 3]))]}, {"op": "cells", "cells": [cell()]}, {"op": p(["insert_rows", "delete_rows", "insert_cols", "delete_cols"]), "at": at(), "n": p([1, 2, 30])}, {"op": "size", "rows": 50, "col_widths": {"0": 120}}, {"op": "x"}])   # noqa: E731
        do = lambda what, **b: ("POST", f"/api/memo/sheets/{n}/{what}", "", b)                                                  # noqa: E731
        keep = {"rev": rev, "ops": [op()], "at": 1767225600000}
        return p([lambda: do("save", rev=p([rev, rev, rev, 0]), ops=p([[op()], [op(), op()], [op()], None, []]))] * 4 + [lambda: ("POST", "/api/memo/sheets", "", {"name": p(["", "表", "あ" * 40, "a/b", None])}), lambda: ("GET", "/memo", "", None), lambda: ("GET", "/api/memo/sheets", "", None),
            lambda: ("GET", f"/api/memo/sheets/{n}", "", None), lambda: ("GET", "/memo/print", urlencode({"sheet": p([n, "all", "x"]), **p([{}, {"range": p(["5,2,0,1", "0,0,3,3", "1,2", "x"])}])}), None), lambda: do("backup", **keep), lambda: do("backup", rev=1, ops=[]), lambda: ("GET", f"/api/memo/sheets/{n}/backup", "", None),
            lambda: ("POST", "/api/memo/backup/import", "", {"items": p([{"1": json.dumps(keep), "2": "x"}, {}, None, {"abc": "{}"}, {"3": keep}])}), lambda: do(p(["rename"]), name=p(["新しい", "", "表"])), lambda: do("duplicate"), lambda: do("delete"), lambda: do("restore"), lambda: do("move", to=p([0, 1, 5, "x"])), lambda: do("x")])()

    def stop(self, p) -> tuple:
        """管理者以外停止・控え・終わりの問い合わせ。時は、起点からの秒で進める"""
        post, base = (lambda path, **b: ("POST", path, "", b)), self.start                       # noqa: E731
        word = lambda: {"password": p(["test-pass", "test-pass", "test-pass", "x"])}              # noqa: E731
        health = lambda: ("GET", "/api/health", p(["", "beat=1", "beat=1"]), None)                   # noqa: E731
        ask = ("願い", "PC-9", {"active": True, "id": f"q{self.rnd.randrange(99)}", "by_pc": p(["PC-9", "PC-9", "PC-9", " pc-1"]), "by_login": p(["kanri", ""]), "reason": p(["更新", "", None]), "created_at": base - 100.5, "grace_sec": p([300, 300, 60, None, 0])}, None)
        edit = [post("/api/layout/edit", on=True), post("/api/layout/move", name="lblItem1", x=p([5, 77]), y=33)]
        draw = p([[], [], edit, [("GET", "/inventory", "", None), post("/api/inventory/map/edit", on=True), post("/api/inventory/map/add", name="停止の棚")], [("GET", f"/api/lot/{p(self.lots)}", "", None), lambda: post("/api/selection/pallet/pick", **self.row()), post("/api/selection/send"), ("GET", "/warehouse", "", None)]])
        ticks = [("内", "tick", base + s, None) for s in sorted(self.rnd.sample([0, 5, 29, 31, 65, 200, 299, 301, 400], p([2, 3, 4])))]
        end = p([[], [("内", "leave", 0, None)], [("願い", "PC-9", {"active": False, "id": "x"}, None), ("内", "tick", base + 500, None)], [("願い", "PC-9", "{こわれ", None), ("内", "tick", base + 500, None)], [post("/api/layout/save"), ("内", "tick", base + 250, None)]])
        if self.rnd.random() < .55:
            force = lambda: post("/api/control/stop", **p([{}, {"force": True}]))                 # noqa: E731
            self.queue = draw + [ask] + [x for t in ticks for x in (t, health())] + [force(), post("/api/shutdown")] + end + [("GET", "/api/settings/remote-stop", "", None), ("内", p(["block", "stop_bat"]), 0, None), ("内", "restore", 0, None), ("GET", "/layout", "", None), ("GET", "/inventory", "", None), ("GET", "/warehouse", "", None), health()]
            return ("内", "watch", 0, None)
        other = {"pc": p(["PC-8", "PC-9", "PC-1"]), "login": "aa", "pid": 5, "kind": "desktop", "version": "4.0.0", "started_at": base - 500.5, "beat_at": p([base + .5, base - 400.5, base - 5000.5]), "state": p(["running", "notice", "waiting", "stopped", "forced", "", "zz"]), "detail": p(["", "a、b"]), "request_id": p(["", ask[2]["id"], "q1"])}
        return p([lambda: ("GET", "/api/settings/remote-stop", "", None), lambda: post("/api/settings/remote-stop/start", reason=p(["", " 版上げ ", "あ" * 300, None]), **word()), lambda: post("/api/settings/remote-stop/start", **word()), lambda: post("/api/settings/remote-stop/clear", **word()), lambda: ask, lambda: ("知らせ", other["pc"] + p(["__aa__1", "__bb__2"]), p([other, other, other, "x"]), None),
                  lambda: post("/api/control/stop", **p([{}, {"force": True}])), lambda: post("/api/shutdown", **p([{}, {"force": True}])), health, lambda: ("GET", "/api/jobs", "", None), lambda: ("GET", "/api/busy", "", None), lambda: ("内", p(["block", "stop_bat", "save", "restore"]), 0, None), lambda: post("/api/mode", mode="material"), lambda: post("/api/settings/admin-auth", **word())])()

    def bring(self, p) -> tuple:
        """表を持ってくる・入れ替える"""
        post, from_ = (lambda path, /, **b: ("POST", "/api/settings/" + path, "", b)), self.home / "元"   # noqa: E731
        files = sorted(f.name for f in from_.iterdir() if f.is_file())
        path = lambda: p([getattr(self, "source", ""), str(from_ / p(files)), str(from_ / p(files)), str(from_ / p(files)), p(["", "無い.accdb", str(from_), str(self.home / "py" / "共有" / SHARE)])])   # noqa: E731
        plan = lambda at: ("GET", "/api/settings/table-bring/plan", urlencode({"path": at, **p([{}, {}, {"converter": p([str(from_ / "変換"), str(from_ / "変換"), str(from_), "", "相対"])}])}), None)   # noqa: E731

        def go() -> tuple:
            tables = self.tables or [{"name": "無い表", "exists": False}]
            fit = [t["name"] for t in tables if (t.get("can_refresh") or t.get("can_append"))] or ["BoardMaster"]
            new = [t["name"] for t in tables if not t["exists"]] or ["無い表"]
            every = [t["name"] for t in tables]
            some = lambda names: self.rnd.sample(names, min(len(names), p([1, 1, 2, 5])))           # noqa: E731
            at = p([self.source, self.source, self.source, path()]) if getattr(self, "source", "") else path()
            return p([lambda: post("table-refresh", path=at, tables=some(fit), **p([{}, {"empty_ok": True}, {"empty_ok": True}, {"empty_ok": 1}])), lambda: post("table-refresh", path=at, tables=some(fit), empty_ok=True), lambda: post("table-refresh", path=at, tables=p([some(every), [], "x", None, ["無い"], [5]])), lambda: post("table-bring", path=at, tables=some(new)), lambda: post("table-bring", path=at, tables=some(new)), lambda: post("table-bring", path=at, tables=p([some(every), [], "x", None]))])()
        if self.rnd.random() < .6:
            at = str(from_ / p(files))
            conv = p([[], [("GET", "/api/settings/table-bring/plan", urlencode({"path": at, "converter": str(from_ / "変換")}), None)]])
            self.queue = [post("admin-auth", password="test-pass")] * p([1, 1, 1, 0]) + conv + [plan(at), go, go, plan(at), go, ("GET", "/api/settings/state", "", None)]
            return ("POST", "/api/mode", "", {"mode": p(["material", "material", "material", "field"])})
        body = p([b"", b"SQLite", (from_ / p(files)).read_bytes()])
        return p([lambda: plan(path()), go, lambda: ("GET", "/api/settings/table-bring/progress", "", None), lambda: ("POST", "/api/settings/table-bring/upload", urlencode({"name": p(["落とした.sqlite3", "a/b\\c.accdb", "x.txt", "", "上.DB"]), **p([{}, {"size": len(body)}, {"size": len(body)}, {"size": "5"}, {"size": "x"}])}), body)])()

    def lot(self, p) -> tuple:
        no = p(self.lots)
        get, post = (lambda path, **q: ("GET", path, urlencode(q), None)), (lambda path, **b: ("POST", path, "", b))
        text = p(["R40", "5052", "1000", "A", "TST", "ロット", "製造", "1", "0", "引当", "H112", "無い", "", "Ｒ４００１Ｑ１", "板幅", "S"])
        kinds = [
            lambda: get(f"/api/lot/{no}"), lambda: get(f"/api/lot/{no}"), lambda: get(f"/api/lot/{no.lower()}", box_pick=p(["", "1", "2", "x"])), lambda: get(f"/api/lot/{p(['無い', 'Ｒ４００１Ｑ１', 'r-4001 q1'])}"), lambda: get(f"/api/lot/{no}/peek"),
            lambda: get(f"/api/lot/{no}/hiki/{p(['01', '02', '03', '99'])}", pick=p(["0", "1", "1"])), lambda: post("/api/lot/expand"), lambda: post("/api/lot/expand"), lambda: get("/lot", lot=p(["", no])), lambda: get("/api/lot/plans", refresh=p(["", "1"])),
            lambda: post(f"/api/lot/plans/{p(self.plans)}/seen", opened=p([True, False])), lambda: post(f"/api/lot/plans/{p(self.plans)}/done"), lambda: post("/api/lot/plans/start", lot_no=no, step=p(["all", "open", "orders", "pallet", "", "x"])), lambda: post("/api/lot/plans/start", lot_no=no),
            lambda: get("/api/lot/list"), lambda: post("/api/lot/list/filter/quick", name=p(["plate", "coil", "done", "notdone", "x"])), lambda: post("/api/lot/list/filter/clear"), lambda: post("/api/lot/list/search", text=text), lambda: get("/api/lot/list/suggest", q=text),
            lambda: post("/api/lot/list/filter/remove", index=p([0, 1, -1, "0", "x", None])), lambda: post("/api/lot/list/sort", column=p(["lot_no", "width", "hiki", "final_count", "zaishitsu", "x"])), lambda: post("/api/lot/list/page-size", size=p([50, "100", 7, "x", None])),
            lambda: post("/api/lot/list/filter/add", column=p(["zaishitsu", "width", "hiki", "hiki_count", "final_equipment", "length", "x"]), op=p(["=", "≠", "含む", "≥", "<", "あり", "なし"]), value=p(["5052", "1000", 1, "1", "", "あ", 12.5, None, "nan"])),
            lambda: post("/api/lot/list/saved/" + p(["save", "load", "delete", "load"]), name=p(["板だけ", "あ", "", " 板だけ ", "長" * 25])),
        ]
        if self.rnd.random() < .35:
            self.queue = [post("/api/lot/expand"), get("/api/selection/state")]
            return get(f"/api/lot/{no}")
        return p(kinds)()

    def select(self, p) -> tuple:
        post = lambda path, **b: ("POST", "/api/selection/" + path, "", b)                      # noqa: E731
        s, rows = self.state, self.row()
        (w, l), n = self.size(), p([0, 1, 1, 2, 5, -1, "2", "x", None])
        product = dict(zip(("product_width", "product_length"), p([self.size(), ("", "")])))
        board = p(self.boards) if self.boards else (1000, 2000, "ハードボード")
        ids = [r.get("id") for r in (s.get("admin", {}).get("patterns") or []) if isinstance(r, dict)] + [None, 999]
        kinds = {
            "pallet": [lambda: post("pallet/apply", width=w, length=l), lambda: post("pallet/pick", **rows, **product), lambda: post("pallet/pick", **rows, **product), lambda: post("pallet/list", product_width=w, product_length=l, pallet_width="", pallet_length=""),
                       lambda: post("pallet/list", pallet_width=w, pallet_length=l), lambda: post("pallet/search", product_width=w, product_length=l), lambda: post("pallet/search", **product, pallet_width=w, pallet_length=l), lambda: post("lid/pick", **rows), lambda: post("lid/clear"),
                       lambda: post("product/apply", width=w, length=l)],
            "modes": [lambda: post("toggle/" + p(["fatigue", "show_all", "ex_only", "two_stack", "two_stack", "stock_aware", "x"])), lambda: post("1p0113/force"), lambda: post("protec/force"), lambda: post("1p0113/qty", qty=n), lambda: post("1p0113/size", width=w, length=l),
                      lambda: post("1p0113/size", reset=True), lambda: post("board-type", board_type=p(["ハードボード", "IKボード", "プロテックボード", "無い"]))],
            "boards": [lambda: post("boards/auto-select"), lambda: post("boards/auto-select"), lambda: post("boards/place"), lambda: post("boards/place"), lambda: post("boards/add", category=p(["upper", "lower", "上用", "下用", "x"]), width=board[0], length=board[1], count=n),
                       lambda: post("boards/remove", category=p(["upper", "lower", "上用", "下用"]), index=n), lambda: post("boards/candidate"), lambda: post("boards/use"), lambda: post("boards/clear"), lambda: post("angles/auto"), lambda: post("angles/add", length=p([1000, 2000, "x", 300])),
                       lambda: post("angles/remove", index=n), lambda: post("angles/draw")],
            "records": [lambda: post("auth", password=p([os.environ["PACKAGING_TOOL_ADMIN_PASSWORD"], "ちがう"])), lambda: post("pattern/save"), lambda: post("pattern/load", id=p(ids)), lambda: post("pattern/delete", id=p(ids)), lambda: post("map"), lambda: post("stock"), lambda: post("send"),
                        lambda: post("report/" + p(["label", "cut-request", "x"]) + "/edits", edits=p([{"lot_no": "直した", "memo": 3}, None, {}])), lambda: ("GET", "/report/" + p(["plan", "label", "cut-request", "x"]), urlencode({"t": TOKEN, "use_len_cut": p(["0", "1"])}), None),
                        lambda: ("POST", "/api/selection/report/cut-request/send", "use_len_cut=" + p(["0", "1"]), p([{}, {"again": True}, {"replace": True}, {"edits": {"lot_no": "X1"}}]))],
            "look": [lambda: ("GET", "/selection", "", None), lambda: ("GET", "/api/selection/state", "", None)],
        }
        if self.rnd.random() < .12 and s.get("rows"):
            return self.deep(p, post)
        if self.rnd.random() < .08:
            self.queue = [post("boards/auto-select"), post("boards/place"), post("angles/auto"), post("angles/draw"), post("pattern/save"), post("send"), ("GET", "/report/" + p(["plan", "label", "cut-request"]), "t=" + TOKEN, None)]
        if self.rnd.random() < .02:
            return post("clear")
        return p(kinds[p(["pallet", "pallet", "modes", "boards", "boards", "records", "look"])])()


    def deep(self, p, post) -> tuple:
        """行を選んで、置いて、実績を残して、読み直すまで"""
        row = p(self.state["rows"])
        product = p([{"product_width": str(row["width"] - p([10, 20, 45])), "product_length": str(row["length"] - p([10, 30, 90]))}, {}])
        board = p(self.boards) if self.boards else (600, 900)
        hand = [post("boards/add", category=p(["upper", "lower"]), width=board[0], length=board[1], count=p([1, 2, 3])), post("boards/remove", category=p(["upper", "lower"]), index=0)]
        first = hand if self.rnd.random() < .3 else [post("toggle/" + p(["fatigue", "stock_aware", "two_stack"]))] if self.rnd.random() < .3 else []
        load = lambda what: lambda: post("pattern/" + what, id=next((r.get("id") for r in self.state.get("admin", {}).get("patterns") or []), 1))   # noqa: E731
        self.queue = first + [post("boards/auto-select")] + p([[], [], [post("boards/candidate")], hand[:1], [post("boards/candidate"), post("boards/candidate"), post("boards/candidate")]]) + [
            post("boards/place"), post("angles/auto"), post("angles/draw"), post("auth", password=os.environ["PACKAGING_TOOL_ADMIN_PASSWORD"]), post("pattern/save"), ("GET", "/selection", "", None), post("boards/use"), post("map"), post("stock"),
            ("GET", "/report/" + p(["plan", "label", "cut-request"]), "t=" + TOKEN, None), post("boards/clear")] + p([[], [load("load"), post("boards/place"), post("pattern/save"), load("delete")], [load("load"), ("GET", "/report/plan", "t=" + TOKEN, None)]])
        return post("pallet/pick", **{k: row[k] for k in ("width", "length", "symbol", "id", "code", "unit")}, **product)


# ------------------------------------------------------------------ 比べる
def differences(a: str, b: str) -> str:
    try:
        x, y = json.loads(a), json.loads(b)
    except ValueError:
        return "\n".join(list(difflib.unified_diff(a.splitlines(), b.splitlines(), "Python", "Rust", lineterm="", n=0))[:24])[:3000]
    out: list = []

    def walk(p, q, where):
        if len(out) >= 12 or (type(p) is type(q) and p == q):
            return
        if isinstance(p, dict) and isinstance(q, dict):
            for k in list(p) + [k for k in q if k not in p]:
                walk(p.get(k, "<無い>"), q.get(k, "<無い>"), f"{where}.{k}")
        elif isinstance(p, list) and isinstance(q, list) and len(p) == len(q):
            for i, (u, v) in enumerate(zip(p, q)):
                walk(u, v, f"{where}[{i}]")
        else:
            if isinstance(p, str) and isinstance(q, str) and len(p) > 300:                        # 長い字は、違い始める所から
                at = next((i for i, (u, v) in enumerate(zip(p, q)) if u != v), min(len(p), len(q)))
                p, q = p[max(0, at - 60):], q[max(0, at - 60):]
            out.append(f"  {where}\n    Python: {json.dumps(p, ensure_ascii=False)[:500]}\n    Rust  : {json.dumps(q, ensure_ascii=False)[:500]}")
    walk(x, y, "")
    return "\n".join(out) or "  (並びか書き方の違い)\n" + a[:300] + "\n" + b[:300]


def dump(path: Path) -> list[str]:
    conn = sqlite3.connect(path)
    out = []
    for (name,) in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name").fetchall():
        rows = [hide(f"{name}: {row}") for row in conn.execute(f'SELECT * FROM "{name}"')]
        out += sorted(rows) if name == "Access同期記録" or path.name == SHARE else rows          # 送る順は、でたらめな番号の順(中身の順ではない)
    conn.close()
    return out


def play(seed: int, steps: int, exe: Path, keep: bool) -> int:
    rnd = random.Random(seed)
    home = Path(tempfile.mkdtemp(prefix=f"screen{seed}_")).resolve()                             # Windows の短い名前(RUNNER~1)を、ふつうの名前に
    os.environ.update({"PACKAGING_TOOL_DISTRIBUTION_DIR": str(home / "py" / "配布設定"), "PACKAGING_TOOL_EXPORT_DIR": str(home / "py" / "書き出し"), "PACKAGING_TOOL_DB_PATH": str(home / "py" / "手元.db"), "PACKAGING_TOOL_CONFIG_PATH": str(home / "py" / "user_config.json"), "PACKAGING_TOOL_MASTER_DB_DIR": str(home / "py" / "共有"), "PACKAGING_TOOL_WAIT_SEC": "60",
                       "PACKAGING_TOOL_LOT_DB_DIR": str(home / "仕掛"), "PACKAGING_TOOL_ADMIN_PASSWORD": "test-pass", "LOCALAPPDATA": str(home / "py" / "local"), "XDG_DATA_HOME": str(home / "py" / "local"), "USERNAME": "tester", "COMPUTERNAME": "PC-1"})
    for d in ("py", "rs", "py/共有", "rs/共有", "仕掛", "仕掛2"):
        (home / d).mkdir()
    sys.path.insert(0, str(ROOT))
    platform.node = lambda: os.environ["COMPUTERNAME"]                                          # 端末名は、両方で同じに
    from app import app_config
    from packaging_tool import access_control, config, db
    me = access_control.current_identity()
    (home / "py" / "user_config.json").write_text(json.dumps(rnd.choice([{}, {"position": "HVC"}, {"position": "L-1", "theme": "dark"}])), "utf-8")
    conn = sqlite3.connect(home / "py" / "手元.db")
    conn.row_factory = sqlite3.Row
    db.apply_schema(conn)
    fill(conn, rnd, (me.login_id, me.pc_name))
    conn.commit()
    player = Player(rnd, conn)
    player.home = home
    make_ledger(conn, home, random.Random(seed + 3 * 10**6))
    if seed % 4:
        make_share(home / "py" / "共有" / SHARE, random.Random(seed + 10**6), (me.login_id, me.pc_name))
        make_rules(home / "py" / "共有" / RULES_FILE, random.Random(seed + 2 * 10**6))
        if seed % 8 != 1:
            make_fit(home / "py" / "共有" / FIT, seed % 2 == 0)
        for f in (home / "py" / "共有").iterdir():
            shutil.copy(f, home / "rs" / "共有" / f.name)
    make_sources(home / "元", seed, (me.login_id, me.pc_name))
    conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    conn.close()
    for f in ("手元.db", "user_config.json"):
        shutil.copy(home / "py" / f, home / "rs" / f)
    mode = rnd.choice(["field", "field", "field", "material"])
    py = Flask(mode)
    c = py.app.config
    (config.LOG_DIR).mkdir(parents=True, exist_ok=True)
    old_logs(config.LOG_DIR, app_config.local_dir("logs") / "selection")
    shutil.copytree(app_config.local_root(), side(app_config.local_root(), "rs"), dirs_exist_ok=True)
    conf = {"root": str(ROOT), "db": str(home / "rs" / "手元.db"), "shared": str(home / "rs" / "共有"), "lot_dir": str(home / "仕掛"), "export": str(home / "rs" / "書き出し"), "log_dir": side(config.LOG_DIR, "rs"), "local": side(app_config.local_root(), "rs"), "app_id": c["APP_ID"], "version": c["VERSION"],
            "display_name": c["DISPLAY_NAME"], "token": TOKEN, "port": 8713, "health_poll_sec": app_config.health_poll_seconds(), "job_poll_ms": app_config.job_poll_ms(), "settings": str(home / "rs" / "user_config.json"), "floor_plan": str(home / "rs" / "floor_plan.json"),
            "login_id": me.login_id, "pc_name": me.pc_name, "admin_default": "test-pass", "mode": mode, "log": True, "python": sys.executable}
    rs = Rust(exe, conf, home)
    bad, past, count = 0, [], {}
    for n in range(steps):
        if seed % 4 and rnd.random() < 0.12:
            past.append(("外", elsewhere(home, rnd), "", None))
        ask = player.next()
        if ask[0] in ("願い", "知らせ"):                                                          # ほかの端末が共有に置く
            for who in ("py", "rs"):
                spot = home / who / "共有" / "管理者以外停止" / ("お願い.json" if ask[0] == "願い" else f"稼働中/{ask[1]}.json")
                if (home / who / "共有" / SHARE).exists():
                    spot.parent.mkdir(parents=True, exist_ok=True)
                    spot.write_text(ask[2] if isinstance(ask[2], str) else json.dumps(ask[2], ensure_ascii=False), "utf-8")
            past.append(ask)
            continue
        if ask[0] in ("POST", "内") and (late := time.time() % 1) > 0.6:                                 # 「同じ秒の同じ実績は1件」などがあるので、片方だけ秒をまたがないように
            time.sleep(1.001 - late)
        if ask[0] == "内":
            a, b = ((200, "", json.dumps(x.inner(ask[1], ask[2]), ensure_ascii=False)) for x in (py, rs))
        else:
            a, b = py.send(*ask), rs.send(*ask)
        b = (b[0], b[1], side(b[2], "py"))
        if "settings" in ask[1]:                                                                 # Python の版は、Rust だけの版には無い
            a = (a[0], a[1], a[2].replace(PYTHON, "-"))
            b = (b[0], b[1], b[2].replace(">使っていません<", ">-<").replace(json.dumps("使っていません"), '"-"'))
        if ask[1] == "/api/pallet-fit/plan" and a[0] == b[0] == 200:
            rs.ids[json.loads(a[2])["plan"]["id"]] = json.loads(b[2])["plan"]["id"]
        player.saw(ask[1], a[2])
        past.append(ask)
        count[a[0]] = count.get(a[0], 0) + 1
        if os.environ.get("SCREEN_COUNT"):
            where = re.sub(r"R\d+Q\d|plan-\d+|TST\d+", "*", ask[1])
            print(f"数 {a[0]} {ask[0]} {where}")
            if os.environ["SCREEN_COUNT"] == "3":
                print("数  ", *(sum(len(f.read_bytes().splitlines()) for f in (home / d / "local").rglob("*取り込み診断*")) for d in ("py", "rs")), *((home / d / "共有" / SHARE).stat().st_mtime_ns // 10**6 % 10**7 if (home / d / "共有" / SHARE).exists() else 0 for d in ("py", "rs")))
            if os.environ["SCREEN_COUNT"] == "2":
                print("数  ", str(ask[3])[:300], a[2][:0], *(f"{k}={json.loads(x[2])['boards']['board_type']} {json.loads(x[2]).get('message')}" for k, x in (("py", a), ("rs", b)) if '"candidate_note"' in x[2]))
        x, y = (a[0], a[1], hide(a[2])), (b[0], b[1], hide(b[2]))
        if x != y:
            bad += 1
            print(f"[NG] 種 {seed} の {n + 1} 番目 {ask[0]} {ask[1]}?{ask[2]} {str(ask[3])[:600]}\n  答え {x[:2]} / {y[:2]}\n{differences(x[2], y[2])}")
            print("  その前: " + " → ".join(f"{q[1]} {str(q[3])[:300] if q[3] else q[2]}" for q in past[-5:-1]))
            break
    for where in ["手元.db", f"共有/{SHARE}", f"切断中/{SHARE}", f"共有/{FIT}", f"切断中/{FIT}"]:
        if bad or not (home / "py" / where).exists():
            continue
        gap = [d for d in difflib.unified_diff(dump(home / "py" / where), [side(x, "py") for x in dump(home / "rs" / where)], "Python", "Rust", lineterm="", n=0)]
        if gap:
            bad = 1
            print(f"[NG] 種 {seed}: {where} が違います\n" + "\n".join(gap[:20])[:3000])
    for where in ["floor_plan.json", "pallet_map.json"]:
        x, y = ((home / d / where).read_text("utf-8") if (home / d / where).exists() else "(無い)" for d in ("py", "rs"))
        if not bad and x != y:
            bad = 1
            print(f"[NG] 種 {seed}: {where} が違います\n{differences(x, y)}")
    local = app_config.local_root().relative_to(home / "py")
    places = ["書き出し", "配布設定", "別の出力", f"{local}/data/memo_backup", f"{local}/logs/selection", f"{local}/work", "共有/管理者以外停止", "切断中/管理者以外停止", "停止控え"]
    trees = []
    for d in ("py", "rs"):
        tree = {"user_config.json": home / d / "user_config.json"}
        for f in (f for where in places for f in sorted((home / d / where).rglob("*")) if f.is_file()):
            name = hide(f.relative_to(home / d).as_posix())
            if "停止控え/戻した" in name and name in tree:
                continue                                   # 名前は秒まで。同じ秒に2回移すと1つになるので、数は比べない
            tree[name + "'" * sum(k.rstrip("'") == name for k in tree)] = f
        trees.append(tree)
    if not bad and list(trees[0]) != list(trees[1]):
        bad = 1
        print(f"[NG] 種 {seed}: 書き出したファイルが違います\n  Python: {list(trees[0])}\n  Rust  : {list(trees[1])}")
    for where in [] if bad else trees[0]:
        x, y = ("\n".join(dump(t[where])) if t[where].read_bytes().startswith(b"SQLite format 3") else hide(t[where].read_bytes().decode("utf-8", "replace").replace("\r\n", "\n")) for t in trees)
        y = side(y, "py")
        if x != y and not ("memo_backup" in where and json.loads(trees[0][where].read_bytes()) == json.loads(trees[1][where].read_bytes())):
            bad = 1
            print(f"[NG] 種 {seed}: {where} の中身が違います\n{differences(x, y)}")
    rs.p.stdin.close()
    rs.p.wait(20)
    print(f"種 {seed} ({mode}): {'食い違い' if bad else '一致'} {n + 1} 件 {count}", flush=True)
    if keep:
        print("  置き場所:", home)
    else:
        shutil.rmtree(home, ignore_errors=True)
    return bad


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--seeds", default="0-11")
    ap.add_argument("--steps", type=int, default=60)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--exe", type=Path, default=ROOT / "src-tauri" / "target" / "debug" / ("pt_answers.exe" if os.name == "nt" else "pt_answers"))
    ap.add_argument("--keep", action="store_true")
    ap.add_argument("--one", type=int)
    a = ap.parse_args()
    if a.one is not None:
        return play(a.one, a.steps, a.exe, a.keep)
    low, _, high = a.seeds.partition("-")
    left, going, bad = list(range(int(low), int(high or low) + 1)), [], 0
    while left or going:
        while left and len(going) < a.jobs:
            going.append(subprocess.Popen([sys.executable, __file__, "--one", str(left.pop(0)), "--steps", str(a.steps), "--exe", str(a.exe)] + (["--keep"] if a.keep else []), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8"))
        text = going[0].communicate()[0]
        code = going.pop(0).returncode
        bad += code != 0
        shown = [x for x in text.splitlines() if x.startswith(("種 ", "数 ")) or code and not re.match(r"\d{4}/\d\d/\d\d .* \| (DEBUG|INFO|WARNING) \|", x)]
        print("\n".join(shown))
    print(f"結果: {'NG' if bad else 'OK'}(食い違った種 {bad})")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
