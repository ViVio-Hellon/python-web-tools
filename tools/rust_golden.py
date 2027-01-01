# -*- coding: utf-8 -*-
"""Python の答えを「見本」に固める(Rust 版の業務の処理が同じ答えを出すかを確かめるため)

    python tools/rust_golden.py            見本を作り直す(src-tauri/biz/tests/golden/)
    python tools/rust_golden.py --check    いまの Python の答えと、置いてある見本が同じかを見る(違えば 1)
    python tools/rust_golden.py --many --out <フォルダ>
                                           乱数の入力をたくさん足した見本を別の所へ作る(大きい照合)
                                           → 環境変数 PT_GOLDEN_DIR=<フォルダ> で cargo test -p pt-biz

**計算を直したら見本も作り直す。** `tests/test_rust_golden.py` が、直し忘れ(見本と Python の食い違い)を見つける。
作りは Coil-tools の tools/rust_golden.py とそろえてある。

共有フォルダ・この PC の手元DB には触らない。使うのはメモリの DB と、一時フォルダに作った作り物だけ。

値の書き方: 小数は {"f": "repr"}、バイト列は {"b": "16進"}、i64 に入らない整数は {"i": "10進"}、
例外で止まるものは {"err": true}。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import logging
import os
import random
import re
import sys
import tempfile
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "src-tauri" / "biz" / "tests" / "golden"

# 手元の設定・DB・ログをいつもの場所に作らせない(読み込む前に決める)
_WORK = Path(tempfile.mkdtemp(prefix="pt-golden-"))
os.environ["PACKAGING_TOOL_LOCAL_DIR"] = str(_WORK / "local")
os.environ["PACKAGING_TOOL_LOG_DIR"] = str(_WORK / "log")
os.environ["PACKAGING_TOOL_CONFIG_PATH"] = str(_WORK / "user_config.json")
os.environ["PACKAGING_TOOL_DB_PATH"] = str(_WORK / "local.db")
sys.path.insert(0, str(ROOT))
logging.disable(logging.CRITICAL)                   # 見本を作る間は、何も記録しない

I64 = 2 ** 63


def enc(value):
    """JSON に入れる形へ。"""
    if isinstance(value, bool) or value is None or isinstance(value, str):
        return value
    if isinstance(value, int):
        return value if -I64 <= value < I64 else {"i": str(value)}
    if isinstance(value, float):
        return {"f": repr(value)}
    if isinstance(value, bytes):
        return {"b": value.hex()}
    if isinstance(value, Path):
        return str(value)
    if isinstance(value, dict):
        return {k: enc(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [enc(v) for v in value]
    raise TypeError(type(value))


def answer(fn, *args):
    try:
        return enc(fn(*args))
    except Exception:                               # noqa: BLE001 - 例外で止まることも答えのうち
        return {"err": True}


# ------------------------------------------------------------------
# 土1 取り込みの値の読み替え(packaging_tool/import_specs.py)
# ------------------------------------------------------------------
FIXED_VALUES = [
    None, True, False, 0, 1, -1, 7, 2 ** 62, -(2 ** 62),
    0.0, -0.0, 0.5, 1.5, 2.5, 3.5, -2.5, 2.9, 2971.5, 1e15, 1e300, -1e300, 9.2e18, 1e-7,
    float("inf"), float("-inf"), float("nan"),
    "", " ", "　", "12", " 12 ", "12.5", "12abc", "abc", "1e3", "1E-2", "１２", "１２．５", "+3", "-3.0", "3.",
    ".5", "1_000", "1__0", "_1", "inf", "-Infinity", "nan", "9e999", "0x10", "1,000", "True", "yes", "Yes", "YES",
    "no", "No", "N", "n", "×", "x", "X", "無効", "off", "OFF", "false", "FALSE", "falſe", "○", "-1", "0", "00",
    "2024-01-05 08:09:10", "2024/1/5 8:9:10", "2024/1/5", "2024-1-5", "2024-01-05T08:09:10", "2024/02/30",
    "2024/02/29", "2023/02/29", "2024/13/01", "2024/1/ 5", "24/1/5", "2024/01/05 24:00:00", "2024/01/05 23:59:60",
    "2024/01/05 23:60:00", "0000/01/01", "2024/1/5 8:9", "２０２４/1/5", "令和6年1月5日", "2024.01.05",
    b"abc", b"\x82\xa0", b"\x87\x40", b"\xff\xfe", b"\x80", b"\xa0", b"\xfd", b"\x82", b"  \x83\x5c  ",
    "\u2003x\u2003", "\x1c12\x1f",
]


def random_values(rng: random.Random, n: int) -> list:
    out = []
    pieces = ["1", "2", "9", "0", ".", "-", "+", "e", "E", "_", " ", "５", "x", "/", ":", "T", "２", "a"]
    for _ in range(n):
        kind = rng.randrange(6)
        if kind == 0:
            out.append(rng.uniform(-1e6, 1e6))
        elif kind == 1:
            out.append(rng.choice([0.5, 1.5, 2.5]) + rng.randrange(-1000, 1000))
        elif kind == 2:
            out.append(rng.randrange(-10 ** 6, 10 ** 6))
        elif kind == 3:
            out.append("".join(rng.choice(pieces) for _ in range(rng.randrange(1, 8))))
        elif kind == 4:
            y, m, d = rng.randrange(1990, 2040), rng.randrange(0, 14), rng.randrange(0, 33)
            sep = rng.choice("-/")
            text = f"{y}{sep}{m}{sep}{d}"
            if rng.random() < 0.6:
                text += f"{rng.choice(' T')}{rng.randrange(0, 26)}:{rng.randrange(0, 62)}:{rng.randrange(0, 62)}"
            out.append(text)
        else:
            out.append(bytes(rng.randrange(256) for _ in range(rng.randrange(1, 6))))
    return out


def golden_import_values(many: int) -> dict:
    from packaging_tool import import_specs as s
    values = FIXED_VALUES + random_values(random.Random(410), 300 + many)
    rows = []
    for v in values:
        rows.append({
            "in": enc(v),
            "_text": answer(s._text, v),
            "to_int": answer(s.to_int, v),
            "to_real": answer(s.to_real, v),
            "to_number": answer(s.to_number, v),
            "clng": answer(s.clng, v),
            "to_flag": answer(s.to_flag, v),
            "to_datetime_text": answer(s.to_datetime_text, v),
        })
    # CP932 の2バイトの字は、取りうる組み合わせを全部(先頭 0x81〜0xFC × 後ろ 0x40〜0xFC)
    codes = []
    for lead in list(range(0x81, 0xA0)) + list(range(0xE0, 0xFD)):
        for trail in range(0x40, 0xFD):
            raw = bytes([lead, trail])
            codes.append([raw.hex(), answer(s._text, raw)])
    return {"rows": rows, "cp932": codes}


# ------------------------------------------------------------------
# 土2 取り込み元の読み方(packaging_tool/source_db.py)
# ------------------------------------------------------------------
# 試験用の取り込み元の作り方。SQL は Python と Rust が同じものを流す(同じ中身のファイルになる)。
# "raw" はファイルの中身そのもの(16進)、"wal": True は WAL の形で作る、"stale_wal" は隣に置く -wal の中身
SOURCES = [
    {"name": "utf8.sqlite3", "sql": [
        'CREATE TABLE "梱包資材" ("資材コード" TEXT, "名称" TEXT, "幅" INTEGER, "比重" REAL)',
        "INSERT INTO \"梱包資材\" VALUES ('A1', '上蓋', 100, 0.5)",
        "INSERT INTO \"梱包資材\" VALUES ('B2', '①ローマⅢ', NULL, 1.25)",
        'CREATE TABLE "空の表" (x)',
    ]},
    {"name": "cp932.sqlite3", "sql": [
        'CREATE TABLE "ﾛｯﾄ" ("ﾛｯﾄ番号", "品名", "数")',
        "INSERT INTO \"ﾛｯﾄ\" VALUES ('L001', CAST(X'8FE38A57' AS TEXT), 3)",
        "INSERT INTO \"ﾛｯﾄ\" VALUES ('L002', CAST(X'87408741' AS TEXT), 4)",
        "INSERT INTO \"ﾛｯﾄ\" VALUES ('L003', CAST(X'E0A08140' AS TEXT), 5)",
    ]},
    {"name": "mixed.sqlite3", "sql": [
        'CREATE TABLE t (a, b)',
        "INSERT INTO t VALUES ('上蓋', 1)", "INSERT INTO t VALUES ('下箱', 2)", "INSERT INTO t VALUES ('横板', 3)",
        "INSERT INTO t VALUES (CAST(X'8FE38A57' AS TEXT), 4)",
        "INSERT INTO t VALUES (CAST(X'FFFE' AS TEXT), 5)",
    ]},
    {"name": "access.sqlite3", "sql": [
        'CREATE TABLE "MSysObjects" (Name, Data)',
        "INSERT INTO \"MSysObjects\" VALUES (CAST(X'8FE38A578FE38A57' AS TEXT), CAST(X'8FE3' AS TEXT))",
        'CREATE TABLE "f_0123456789ABCDEF0123456789abcdef_添付" (v)',
        "INSERT INTO \"f_0123456789ABCDEF0123456789abcdef_添付\" VALUES (CAST(X'8FE38A57' AS TEXT))",
        'CREATE TABLE "保護材" (名前, 画像 BLOB)',
        "INSERT INTO \"保護材\" VALUES ('上蓋', X'8FE38A57FF')",
    ]},
    {"name": "blobs.db", "sql": [
        'CREATE TABLE b (k, v)',
        "INSERT INTO b VALUES ('x', X'8FE38A57')", "INSERT INTO b VALUES ('y', X'00FF')",
        "INSERT INTO b VALUES ('z', CAST(X'8FE38A57' AS TEXT))",
    ]},
    {"name": "dupcols.sqlite3", "sql": ['CREATE TABLE d (a, b)', "INSERT INTO d VALUES (1, 2)"],
     "queries": ["SELECT a, b AS a FROM d", "SELECT * FROM d WHERE a = ?", "SELECT * FROM nothing"]},
    {"name": "wal.sqlite3", "wal": True, "sql": ['CREATE TABLE w (n)', "INSERT INTO w VALUES (7)"]},
    {"name": "stale.sqlite3", "stale_wal": "00112233", "sql": ['CREATE TABLE s (n)', "INSERT INTO s VALUES (1)"]},
    {"name": "notsqlite.sqlite3", "raw": "68656c6c6f20776f726c64"},
    {"name": "empty.sqlite3", "raw": ""},
    {"name": "台帳/SIKALOT.sqlite3", "sql": ['CREATE TABLE "仕掛" (ロット)', "INSERT INTO \"仕掛\" VALUES ('X1')"]},
    {"name": "台帳/SIKAHIKI.sqlite3", "raw": "6e6f74"},
    {"name": "台帳/梱包資材マスタ.sqlite3", "sql": ['CREATE TABLE m (n)', "INSERT INTO m VALUES (1)"]},
    {"name": "Sub/Upper.DB", "sql": ['CREATE TABLE u (n)']},
    {"name": "Sub/.hidden.sqlite3", "sql": ['CREATE TABLE h (n)']},
    {"name": "Sub/other.txt", "raw": "00"},
]


def make_sources(base: Path) -> None:
    import sqlite3
    for spec in SOURCES:
        path = base / spec["name"]
        path.parent.mkdir(parents=True, exist_ok=True)
        if "raw" in spec:
            path.write_bytes(bytes.fromhex(spec["raw"]))
            continue
        conn = sqlite3.connect(str(path))
        if spec.get("wal"):
            conn.execute("PRAGMA journal_mode=WAL")
        for sql in spec["sql"]:
            conn.execute(sql)
        conn.commit()
        conn.close()
        if "stale_wal" in spec:
            Path(str(path) + "-wal").write_bytes(bytes.fromhex(spec["stale_wal"]))


def golden_sources(many: int) -> dict:
    from packaging_tool import config
    from packaging_tool import source_db as s

    base = Path(tempfile.mkdtemp(prefix="pt-src-"))
    make_sources(base)
    ledger = base / "台帳"
    # 仕掛台帳の置き場所: 第1パスを試験のフォルダへ(名前は本物の決まりのまま)
    config.lot_db_dirs = lambda: [ledger]
    config.ls4_db_dir = lambda: None
    stems = sorted({Path(n).stem.lower() for n in config.LOT_DB_FILES.values()}
                   | {Path(n).stem.lower() for n in config.lot_db2_files().values()}
                   | {Path(config.ls4_db2_name()).stem.lower()})

    def rel(text):
        return str(text).replace(str(base), "<D>")

    def norm(v):
        v = enc(v)
        if isinstance(v, str):
            return rel(v)
        if isinstance(v, list):
            return [norm(x) for x in v]
        if isinstance(v, dict):
            return {k: norm(x) for k, x in v.items()}
        return v

    def guard(fn, *args):
        try:
            return {"ok": norm(fn(*args))}
        except Exception as exc:                    # noqa: BLE001
            return {"err": rel(str(exc))}

    files = []
    for spec in SOURCES:
        path = base / spec["name"]
        p = s.probe(path)
        out = {
            "name": spec["name"],
            "probe": {"exists": p.exists, "size": p.size, "is_sqlite": p.is_sqlite, "opened_by": p.opened_by,
                      "journal": p.journal, "sidecars": p.sidecars, "tables": p.tables, "encoding": p.encoding,
                      "attempts": [[n, bool(w)] for n, w in p.attempts], "error": rel(p.error)},
            "is_wal_file": s.is_wal_file(path), "has_stale_wal": s.has_stale_wal(path),
            "is_lot_ledger": s.is_lot_ledger(Path(os.path.abspath(path))),
            "is_readable": s.is_readable(path),
            "list_tables": guard(s.list_tables, path), "list_tables_strict": guard(lambda q: s.list_tables(q, strict=True), path),
            "table_counts": guard(s.table_counts, path),
            "tables": {},
            "queries": [],
        }
        for table in (p.tables or []):
            out["tables"][table] = {
                "columns": guard(s.columns, path, table),
                "rows": guard(lambda q, t: [list(r.items()) for r in s.read_table(q, t)], path, table),
            }
        for sql in spec.get("queries", []):
            params = (1,) if "?" in sql else ()
            out["queries"].append({"sql": sql, "params": list(params),
                                   "rows": guard(lambda q: [list(r.items()) for r in s.read_query(q, sql, params)], path)})
        files.append(out)

    # 書き戻し(共有の写しではなく、試験のフォルダのファイルに書く)
    target = base / "utf8.sqlite3"
    writes = []
    with s.connect(target) as conn:
        steps = [
            ("insert", lambda: conn.insert("梱包資材", {"資材コード": "C3", "名称": "横板", "幅": 7})),
            ("update", lambda: conn.update("梱包資材", {"幅": 8}, {"資材コード": "C3"})),
            ("update_none", lambda: conn.update("梱包資材", {"幅": 9}, {"資材コード": "無い"})),
            ("delete", lambda: conn.delete("梱包資材", {"資材コード": "C3"})),
            ("execute_ddl", lambda: conn.execute('CREATE TABLE "追加" (x)')),
            ("duplicate", lambda: conn.execute('CREATE TABLE "追加" (x)')),
            ("update_no_where", lambda: conn.update("梱包資材", {"幅": 1}, {})),
            ("insert_empty", lambda: conn.insert("梱包資材", {})),
            ("query", lambda: [list(r.items()) for r in conn.query('SELECT "資材コード", "幅" FROM "梱包資材" ORDER BY 1')]),
            ("table_names", lambda: conn.table_names()),
        ]
        for name, fn in steps:
            writes.append([name, guard(fn)])

        def tx_ok():
            with conn.transaction() as tx:
                a = tx.insert("梱包資材", {"資材コード": "T1"})
                b = tx.execute('UPDATE "梱包資材" SET "幅" = 5 WHERE "資材コード" = ?', ("T1",))
            return [a > 0, b]

        def tx_fail():
            with conn.transaction() as tx:
                tx.insert("梱包資材", {"資材コード": "T2"})
                tx.execute('INSERT INTO "無い表" VALUES (1)')
            return "通った"

        writes.append(["tx_ok", guard(tx_ok)])
        writes.append(["tx_fail", guard(tx_fail)])
        writes.append(["after_tx", guard(lambda: [list(r.items()) for r in conn.query(
            'SELECT "資材コード", "幅" FROM "梱包資材" ORDER BY 1')])])
    try:
        s.connect(base / "stale.sqlite3")
        stale_write = {"ok": True}
    except Exception as exc:                        # noqa: BLE001
        stale_write = {"err": rel(str(exc))}

    finds = []
    for d, names in (("", ["utf8", "UTF8.db", "blobs.sqlite3", "無い"]), ("Sub", ["upper", "hidden", ".hidden"]),
                     ("無いフォルダ", ["x"])):
        finds.append({"dir": d, "names": names, "find": norm(s.find(base / d, *names)),
                      "each": [norm(s.find(base / d, n)) for n in names],
                      "named": [norm(s.find_named(base / d, n)) for n in names + ["blobs.db", " utf8.sqlite3 ", "x.", ""]]})
    listing = {d: norm(s.list_source_files(base / d)) for d in ("", "Sub", "台帳", "無い")}

    messages = ["database is locked", "Database Busy", "UNIQUE constraint failed: t.a", "CHECK constraint failed",
                "duplicate column name: x", "table x already exists", "no such table: x", "no such column: y", "other"]
    kinds = [[m, s.is_lock_error(m), s.is_duplicate_error(m), s.is_already_exists_error(m), s.is_missing_error(m)]
             for m in messages]
    uris = [[str(p), s.to_uri(PurePosixPath(p))] for p in ("/tmp/a b/梱包.sqlite3", "/x/%25/y#?.db")]
    uris_unc = [[p, s.to_uri(Path(p))] for p in ("\\\\srv\\共有\\x.sqlite3", "//srv/share/y z.db")]
    quotes = [[n, s.quote_identifier(n)] for n in ("a", 'we"ird', "日本語", "")]
    return {"sources": SOURCES, "ledger_stems": stems, "files": files, "writes": writes, "stale_write": stale_write,
            "finds": finds, "listing": listing, "kinds": kinds, "uris": uris, "uris_unc": uris_unc, "quotes": quotes}


def golden_pick(many: int) -> dict:
    """取り込み元のファイルの選び方(sync_sources)と、第1パスの失敗の数え方(lot_first_failures)。"""
    import sqlite3
    from datetime import datetime as real_datetime

    from packaging_tool import import_specs, lot_first_failures as lf, sync_sources as ss

    base = Path(tempfile.mkdtemp(prefix="pt-pick-"))
    folders = {
        "one": ["別名マスタ.sqlite3", "SIKALOT.sqlite3", "看板マスタ.sqlite3", "x.sqlite3.pending_1", "メモ.txt"],
        "named": ["梱包資材マスタ.db", "ほか.sqlite3"],
        "many": ["a.sqlite3", "b.db", "c.bak-1.sqlite3", "d.bak_2.db", "e.sqlite3.tmp", "PalletThresholdMaster.sqlite3",
                 "sikahiki.db", "f.pending_x.sqlite3"],
        "empty": [],
        "lots": ["SIKALOT.sqlite3", "SIKAHIKI.DB", "LS4LOT.sqlite3"] + [f"z{i}.sqlite3" for i in range(10)],
    }
    for name, files in folders.items():
        (base / name).mkdir()
        for f in files:
            (base / name / f).write_bytes(b"x")

    def rel(v):
        return None if v is None else str(v).replace(str(base), "<D>")

    pick = []
    for name in list(folders) + ["無い"]:
        d = base / name
        pick.append({
            "dir": name,
            "candidates": [rel(p) for p in ss.material_candidates(d)],
            "find": rel(ss.find_material_db(d)),
            "why": rel(ss.material_db_missing_why(d)),
            "written": rel(ss.where_written(ss.find_material_db(d))),
            "describe": rel(ss.describe_dir(d, ["SIKALOT.sqlite3", "SIKAHIKI.sqlite3"])),
        })
    second = []
    for table in import_specs.LOT_IMPORT_SPECS:
        wanted = [src for _c, src, _f in import_specs.LOT_IMPORT_SPECS[table]]
        may_lack = sorted(import_specs.OPTIONAL_COLUMNS.get(table, frozenset()))
        for have in ([], wanted, wanted[: len(wanted) // 2], wanted[1:] + ["余計"]):
            db = base / f"second_{len(second)}.sqlite3"
            conn = sqlite3.connect(str(db))
            cols = ", ".join(source_quote(c) for c in have) or "dummy"
            conn.execute(f"CREATE TABLE {source_quote(import_specs.LOT_SOURCE_TABLE)} ({cols})")
            conn.commit()
            conn.close()
            got = ss.second_missing_columns(db, table) if have else []
            second.append({"table": table, "have": have, "wanted": wanted, "may_lack": may_lack, "missing": got})

    # 第1パスの失敗: 時刻を決めて数える
    clock = {"now": real_datetime(2026, 12, 30, 8, 0, 0)}

    class Fake(real_datetime):
        @classmethod
        def now(cls, tz=None):
            return clock["now"]

    lf.datetime = Fake
    conn = sqlite3.connect(":memory:")
    steps = [("failed", "仕掛ロット", "届かない", 0), ("failed", "仕掛ロット", "届かない", 10),
             ("failed", "仕掛ロット", "届かない", 61), ("failed", "仕掛受注", "壊れている", 70),
             ("failed", "仕掛ロット", "まだ", 130), ("failed", "仕掛ロット", "まだ", 131),
             ("succeeded", "仕掛受注", "", 140), ("failed", "仕掛受注", "また", 150),
             ("failed", "仕掛ロット", "時計が戻った", 20), ("bad_last", "仕掛引当", "", 200),
             ("failed", "仕掛引当", "読めない最後", 201)]
    seq = []
    from datetime import timedelta
    for op, table, why, sec in steps:
        clock["now"] = real_datetime(2026, 12, 30, 8, 0, 0) + timedelta(seconds=sec)
        now = clock["now"].strftime("%Y-%m-%d %H:%M:%S")
        if op == "failed":
            res = list(lf.failed(conn, table, why))
        elif op == "succeeded":
            res = lf.succeeded(conn, table)
        else:
            lf.ensure(conn)
            conn.execute(f'INSERT OR REPLACE INTO "{lf.TABLE}" VALUES (?, 1, ?, ?, ?)', (table, now, "壊れた時刻", "x"))
            conn.commit()
            res = None
        items = lf.current(conn)
        seq.append({"op": op, "table": table, "why": why, "now": now, "result": res,
                    "current": items, "notes": [lf.note(i) for i in items]})
    lf.datetime = real_datetime
    return {"pick": pick, "second": second, "lot_first": seq}


def source_quote(name: str) -> str:
    return '"' + name.replace('"', '""') + '"'


# ------------------------------------------------------------------
# 土3 手元DB(packaging_tool/db.py)
# ------------------------------------------------------------------
DATA = ROOT / "src-tauri" / "biz" / "data"


def local_schema_data() -> dict:
    """Rust 版が持つ手元DB の決まりのデータ(初期値・あとから足す列・表の作り方)。Python の定数から作る。

    **Rust の側のデータ**(src-tauri/biz/data/local_schema.json)。Python の値を直したら作り直す
    (`--check` が食い違いを見つける)。schema.sql は同じファイルを Rust がそのまま読む。
    """
    import sqlite3

    from packaging_tool import (config, db, kanban_shelves as ks, memo_store, outbox_sync, outsource_rules,
                                pallet_limit_rules as pl, pallet_threshold, pattern_store, protec_rules, sync_writeback)

    def rows(seq):
        return [[[k, enc(v)] for k, v in r.items()] for r in seq]

    seeds = [{"table": n, "quote": "[]", "rows": rows(r)} for n, r in pallet_threshold.SEED.items()]
    seeds.append({"table": protec_rules.TABLE, "quote": '"', "rows": rows(protec_rules.SEED)})
    seeds.append({"table": pl.TABLE, "quote": '"', "rows": rows(pl.SEED)})
    seeds.append({"table": ks.TABLE, "quote": '"', "rows": rows(ks.SEED)})
    seeds.append({"group": "outsource", "table": outsource_rules.TABLE, "quote": '"', "rows": rows(outsource_rules.SEED)})
    seeds.append({"group": "outsource", "table": outsource_rules.DETAIL_TABLE, "quote": '"',
                  "rows": rows(outsource_rules.DETAIL_SEED)})
    # 表を作る文(pattern_store・memo_store の ensure_tables が流すもの)
    traced: list = []
    conn = sqlite3.connect(":memory:")
    conn.set_trace_callback(traced.append)
    pattern_store.ensure_tables(conn)
    pattern_ddl = [s for s in traced if s.lstrip().upper().startswith("CREATE")]
    traced.clear()
    memo_store.ensure_tables(conn)
    memo_ddl = [s for s in traced if s.lstrip().upper().startswith("CREATE")]
    conn.close()
    return {
        "seeds": seeds,
        "pattern_ddl": pattern_ddl,
        "memo_ddl": memo_ddl,
        "order_added_columns": [list(x) for x in db._ORDER_ADDED_COLUMNS],
        "writeback": [[s.sqlite_table, s.origin_column, s.key_column] for s in sync_writeback.WRITEBACK_SPECS],
        "sync_log_table": outbox_sync.SYNC_LOG_TABLE, "sync_done": outbox_sync.SYNC_DONE,
        "origin_local": outbox_sync.ORIGIN_LOCAL, "origin_imported": outbox_sync.ORIGIN_IMPORTED,
        "pallet_limit": {"table": pl.TABLE, "added": [list(x) for x in pl.ADDED_COLUMNS],
                         "new": pl.DELIVERY_COLUMN, "old": pl.OLD_DELIVERY_COLUMN},
        "kanban": {"table": ks.TABLE, "added": [list(x) for x in ks.ADDED_COLUMNS], "l1_4_8_68": ks.L1_SHELVES_4_8_68,
                   "l1": ks.L1_SHELVES, "l1_remark": ks.SEED[0]["備考"], "added_rows": rows(ks.ADDED_ROWS)},
        "lot_plan_table": config.TBL_LOT_PLAN,
        "provisional": [[old, getattr(config, attr), attr == "TBL_PT_HEADER"]
                        for old, attr in pattern_store._PROVISIONAL_NAMES.items()],
        "pt_format_ver": config.PT_FORMAT_VER,
    }


# 古い形の手元DB の作り方(apply_schema が作り直す・足す場面)
OLD_SHAPES = {
    "新しく作る": [],
    "古い仕掛ロット": ['CREATE TABLE "仕掛ロット" (ロット番号 TEXT PRIMARY KEY, x)', "INSERT INTO \"仕掛ロット\" VALUES ('L1', 1)"],
    "列の足りない仕掛ロット": ['CREATE TABLE "仕掛ロット" (管理番号 INTEGER PRIMARY KEY, ロット番号 TEXT)'],
    "古い仕掛引当": ['CREATE TABLE "仕掛引当" (引当番号 REAL, 検査番号 TEXT)'],
    "古いボード使用実績": [
        'CREATE TABLE "ボード使用実績" (ボード幅 INTEGER, ボード丈 INTEGER, ボードタイプ TEXT, 使用回数 INTEGER, 最終使用日時 TEXT)',
        "INSERT INTO \"ボード使用実績\" VALUES (900, 1800, 'A', 3, '2026-01-02 03:04:05')",
        "INSERT INTO \"ボード使用実績\" VALUES (900, 1800, 'B', 0, '2026-01-02 03:04:05')"],
    "古いコメント既読": ['CREATE TABLE "発注コメント既読" (コメントID INTEGER PRIMARY KEY)',
                       'INSERT INTO "発注コメント既読" VALUES (5)', 'INSERT INTO "発注コメント既読" VALUES (9)'],
    "列の足りない注文管理": ['CREATE TABLE "資材パレット注文管理" (管理番号 INTEGER PRIMARY KEY AUTOINCREMENT, ロット番号 TEXT)',
                          "INSERT INTO \"資材パレット注文管理\" (ロット番号) VALUES ('L9')"],
    "納入先の列が2つ": None,     # 下で作る(パレット限定条件の今の列 + 納入先)
    "納入先だけ": None,
    "前の版の看板置き場": None,
    "仮の名前の実績": None,
}


def golden_local_db(many: int) -> dict:
    import sqlite3
    from datetime import datetime as real_datetime

    from packaging_tool import db, kanban_shelves as ks, pallet_limit_rules as pl

    data = local_schema_data()
    base = Path(tempfile.mkdtemp(prefix="pt-local-"))
    # 今の形の表の定義(古い形を作るのに使う)
    fresh = sqlite3.connect(":memory:")
    db.apply_schema(fresh)

    def ddl_of(table):
        return fresh.execute("SELECT sql FROM sqlite_master WHERE name = ?", (table,)).fetchone()[0]

    shapes = dict(OLD_SHAPES)
    limit_cols = [r[1] for r in fresh.execute(f'PRAGMA table_info("{pl.TABLE}")')]
    base_cols = [c for c in limit_cols if c not in {x for x, _ in pl.ADDED_COLUMNS}]
    cols_sql = ", ".join(f'"{c}"' for c in base_cols)
    shapes["納入先の列が2つ"] = [
        f'CREATE TABLE "{pl.TABLE}" ({cols_sql}, "納入先名称" TEXT, "納入先" TEXT)',
        f'INSERT INTO "{pl.TABLE}" ("納入先名称", "納入先") VALUES (NULL, \'A社\')',
        f'INSERT INTO "{pl.TABLE}" ("納入先名称", "納入先") VALUES (\'B社\', \'C社\')',
        f'INSERT INTO "{pl.TABLE}" ("納入先名称", "納入先") VALUES (\'\', \'\')']
    shapes["納入先だけ"] = [f'CREATE TABLE "{pl.TABLE}" ({cols_sql}, "納入先" TEXT)',
                          f'INSERT INTO "{pl.TABLE}" ("納入先") VALUES (\'D社\')']
    kcols = [r[1] for r in fresh.execute(f'PRAGMA table_info("{ks.TABLE}")') if r[1] not in ("幅", "丈")]
    kcols_sql = ", ".join(f'"{c}"' if c != "ID" else '"ID" INTEGER PRIMARY KEY AUTOINCREMENT' for c in kcols)
    shapes["前の版の看板置き場"] = [
        f'CREATE TABLE "{ks.TABLE}" ({kcols_sql})',
        f'INSERT INTO "{ks.TABLE}" ("看板", "資材の注記", "置き場") VALUES (\'看板_L1\', \'\', \'{ks.L1_SHELVES_4_8_68}\')',
        f'INSERT INTO "{ks.TABLE}" ("看板", "資材の注記", "置き場") VALUES (\'看板_ＬＶＣ\', NULL, \'lblItem23\')',
        f'INSERT INTO "{ks.TABLE}" ("看板", "資材の注記", "置き場") VALUES (\'看板_L1\', \'大板棚\', \'lblItem14\')']
    header = ddl_of("パレット実績ヘッダ").replace('"パレット実績ヘッダ"', '"実績ヘッダ"', 1)
    if '"実績ヘッダ"' not in header:
        header = header.replace("パレット実績ヘッダ", "実績ヘッダ", 1)
    shapes["仮の名前の実績"] = [header, 'INSERT INTO "実績ヘッダ" (実績ID, 取込元実績ID, 保存形式) VALUES (3, 77, 1)']

    def dump(conn):
        out = []
        for name, kind, sql in conn.execute(
                "SELECT name, type, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name"):
            item = {"name": name, "type": kind, "sql": sql}
            if kind == "table":
                cur = conn.execute(f'SELECT * FROM "{name}" ORDER BY rowid')
                item["rows"] = [[enc(v) for v in r] for r in cur.fetchall()]
            out.append(item)
        return out

    cases = []
    for name, sqls in shapes.items():
        conn = sqlite3.connect(":memory:")
        for sql in sqls:
            conn.execute(sql)
        conn.commit()
        try:
            db.apply_schema(conn)
            error = None
        except sqlite3.Error as exc:                # 作れない古い形は、そこで止まる(止まり方も同じにする)
            error = str(exc)
        again = dump(conn)
        if error is None:
            db.apply_schema(conn)                   # 2回流しても変わらない
        cases.append({"name": name, "sql": sqls, "error": error, "dump": again, "same_twice": dump(conn) == again})
        conn.close()

    # 壊れた手元DB: 退けて作り直す(時刻を決める)
    class Fake(real_datetime):
        @classmethod
        def now(cls, tz=None):
            return real_datetime(2026, 12, 30, 9, 8, 7)

    import datetime as dt_mod
    saved = dt_mod.datetime
    dt_mod.datetime = Fake
    broken = []
    try:
        for label, raw in (("壊れている", b"not a database at all, really" * 10), ("正しい", None), ("空", b"")):
            path = base / f"{label}.db"
            if raw is not None:
                path.write_bytes(raw)
                Path(str(path) + "-wal").write_bytes(b"x")
            try:
                said = db.prepare(path)
            except Exception as exc:                # noqa: BLE001
                said = {"err": str(exc)}
            left = sorted(p.name for p in base.iterdir() if p.name.startswith(label))
            broken.append({"label": label, "raw": None if raw is None else raw.hex(), "said": said, "files": left})
    finally:
        dt_mod.datetime = saved
    corrupt = [[m, db.is_corrupt(sqlite3.DatabaseError(m))] for m in
               ("file is not a database", "database disk image is malformed", "malformed database schema (x)",
                "file is encrypted or is not a database", "database is locked", "no such table: x")]
    return {"cases": cases, "broken": broken, "corrupt": corrupt}


def golden_kit(many: int) -> dict:
    """手元DB の読み書きの手助け(packaging_tool/sqlite_toolkit.py)。"""
    import sqlite3

    from packaging_tool import sqlite_toolkit as kit
    conn = sqlite3.connect(":memory:")
    conn.row_factory = sqlite3.Row
    first = ["CREATE TABLE t (id INTEGER PRIMARY KEY, 名 TEXT UNIQUE, 値 REAL)", "INSERT INTO t VALUES (1, 'あ', 1.5)",
             "INSERT INTO t VALUES (2, 'い', NULL)"]
    for sql in first:
        conn.execute(sql)
    conn.commit()
    R = dict(max_retry=0, retry_wait_sec=0)

    def ex(r):
        return [r.ok, r.rowcount, r.error]
    ops = []
    for how, *a in [["insert", {"名": "う", "値": 3}], ["insert", {"名": "う", "値": 3}], ["insert", {"無い列": 1}],
                    ["key", "id", 1, {"値": 9.5, "名": "え"}], ["key", "id", 99, {"値": 1}], ["key", "id", 2, {"名": "う"}],
                    ["where", "値 > ?", [5], {"値": 0}], ["where", "無い = 1", [], {"値": 0}],
                    ["exec", "DELETE FROM t WHERE 名 = ?", ["え"]], ["exec", "CREATE TABLE u (x)", []],
                    ["exec", "壊れた文", []], ["all", "SELECT * FROM t ORDER BY id", []], ["all", "SELECT * FROM t WHERE id > 50", []],
                    ["all", "SELECT * FROM 無い", []], ["one", "SELECT 名, 値 FROM t ORDER BY id DESC", []],
                    ["one", "SELECT 名 FROM t WHERE 0", []]]:
        if how == "insert":
            r = ex(kit.insert_record(conn, "t", a[0], **R))
        elif how == "key":
            u = kit.update_record(conn, "t", a[0], a[1], a[2], **R)
            r = [u.ok, u.rowcount, u.reason, u.error]
        elif how == "where":
            u = kit.update_record(conn, "t", "", None, a[2], where_clause=a[0], where_params=a[1], **R)
            r = [u.ok, u.rowcount, u.reason, u.error]
        elif how == "exec":
            r = ex(kit.execute_with_retry(conn, a[0], a[1], **R))
        elif how == "all":
            rows = kit.fetch_all(conn, a[0], a[1], **R)
            r = None if rows is None else [[list(x) for x in dict(row).items()] for row in rows]
        else:
            row = kit.fetch_one(conn, a[0], a[1], **R)
            r = None if row is None else [list(x) for x in dict(row).items()]
        ops.append([enc([how] + a), enc(r)])
    conn.close()
    marks = ["file is not a database", "database disk image is malformed", "database is locked",
             "database table is locked", "DATABASE IS BUSY", "no such table: t", "disk I/O error"]
    locks = [[m, kit.is_lock_error(sqlite3.OperationalError(m))] for m in marks]
    texts = ["", "a\tb", "a\r\nb", "a\rb\nc", "  前後  ", "\t\n", "改行\n\nふたつ", "\u3000全角\u3000"]
    sanitize = [[s, kit.sanitize_for_db(s)] for s in texts]
    return {"first": first, "ops": ops, "locks": locks, "sanitize": sanitize}


# ------------------------------------------------------------------
# 土4 ログ・エラーの記録
# ------------------------------------------------------------------
def golden_logs(many: int) -> dict:
    import logging as lg
    from datetime import date, datetime

    from packaging_tool import config, log_names as ln, logging_utils as lu, trace_log as tl, user_log as ul

    out: dict = {}
    out["safe"] = [[n, ln.safe(n)] for n in ["PC01", "a/b:c*?\"<>|d", "", "  ", " 端末 ", "x\\y"]]
    d, w = date(2026, 12, 30), datetime(2026, 12, 30, 9, 8, 7)
    out["names"] = {"day": ln.day_log(d, "PC1"), "error": ln.error_log(w, "PC1"), "diag": ln.diag_log(d, "PC1"),
                    "old_day": ln.old_day_log(d)}
    names = ["packagingtool_PC1_20261230.log", "packagingtool_P_C_1_20261230.log", "packagingtool_取り込み診断_PC1_20261230.log",
             "packagingtool_エラー記録_PC1_202612.jsonl", "packagingtool_PC1_2026123.log", "packagingtool__20261230.log",
             "packagingtool_エラー記録_PC1_20261230.log", "packaging_tool_20261230.log", "取り込み診断_20261230.log",
             "packaging_tool_取り込み診断_20261230.log", "エラー記録_202612.jsonl", "packaging_tool_エラー記録_202612.jsonl",
             "packagingtool_PC1_２０２６１２３０.log", "other_PC1_20261230.log", "packagingtool_PC1_20261230.log.bak"]
    pats = {"Day": (ln.NEW_DAY, ln.OLD_DAY), "Diag": (ln.NEW_DIAG, ln.OLD_DIAG), "Error": (ln.NEW_ERROR, ln.OLD_ERROR)}
    match = []
    for n in names:
        row = {"name": n}
        for k, (new, old) in pats.items():
            m = new.match(n)
            row[k] = [[m.group("pc"), m.groups()[-1]] if m else None, (old.match(n).groups()[-1] if old.match(n) else None)]
        match.append(row)
    out["match"] = match

    # 1行の形
    fmt = lg.Formatter(lu.LINE_FORMAT, lu.DATE_FORMAT)
    lines = []
    for level, op_id, ref, msg in [(lg.INFO, "", "", "ふつう"), (lg.WARNING, "a1b2c3", "", "操作つき"),
                                   (lg.ERROR, "a1b2c3", "E261230-090807-ab", "エラー\n2行目"), (lg.ERROR, "", "E1-x", "番号だけ")]:
        rec = lg.LogRecord("packaging_tool.x", level, "f.py", 1, msg, None, None)
        rec.created = w.timestamp()
        rec.msecs = 0
        rec.op_id = op_id
        rec.ref = ref
        rec.recent_lines = []
        lu._OpFilter().filter(rec)
        lines.append({"level": lg.getLevelName(level), "op_id": op_id, "ref": ref, "message": msg, "line": fmt.format(rec)})
    out["lines"] = lines

    # エラーの番号(乱数は決めた並びにする)
    seq = iter(["0a", "0a", "ff", "10", "0a"] + [f"{i:02x}" for i in range(256)] + ["0a0b", "0a0b", "0c0d"])
    saved = lu.secrets.token_hex
    widths = []

    def fake(n):
        widths.append(n)
        return next(seq)
    lu.secrets.token_hex = fake
    lu._refs_used.clear()
    refs = [lu.new_error_ref(datetime(2026, 12, 30, 9, 8, 7)) for _ in range(3)]
    refs += [lu.new_error_ref(datetime(2026, 12, 30, 9, 8, 8))]
    for _ in range(255):
        lu.new_error_ref(datetime(2026, 12, 30, 9, 9, 0))
    refs += [lu.new_error_ref(datetime(2026, 12, 30, 9, 9, 0)), lu.new_error_ref(datetime(2026, 12, 30, 9, 9, 0))]
    lu.secrets.token_hex = saved
    picks = list(widths)
    out["refs"] = {"picks": ["0a", "0a", "ff", "10", "0a"] + [f"{i:02x}" for i in range(256)] + ["0a0b", "0a0b", "0c0d"],
                   "widths": picks, "refs": refs}

    # エラー記録の1件
    base = Path(tempfile.mkdtemp(prefix="pt-log-"))
    handler = lu._ErrorRecordHandler()
    # 身元(PC・利用者・版)は端末で変わるので、決めた値にする
    lu._who = lambda: {"pc": "PC1", "login": "u1", "version": "9.9.9"}
    who = lu._who()
    entries = []
    for i, (level, kind, keep, detail, op, recent) in enumerate([
            (lg.ERROR, "", False, "", {"id": "a1", "path": "/api/x", "method": "POST"}, ["前の行", "E26-x を含む行"]),
            (lg.WARNING, "共有を読めない(切り分け)", True, "細かく", {}, []),
            (lg.ERROR, "業務", False, "x\ty", None, ["r%d" % k for k in range(60)])]):
        rec = lg.LogRecord("packaging_tool.y", level, "f.py", 1, "起きた: %s", ("値",), None)
        rec.created = w.timestamp()
        rec.ref = "E26-x"
        rec.kind = kind
        rec.keep = keep
        rec.detail = detail
        rec.recent_lines = recent
        if op is not None:
            rec.operation = op
        rec.log_dir = base / f"e{i}"
        (base / f"e{i}").mkdir()
        handler.emit(rec)
        text = next((base / f"e{i}").iterdir()).read_text(encoding="utf-8")
        entries.append({"level": lg.getLevelName(level), "kind": kind, "error": level >= lg.ERROR, "detail": detail,
                        "operation": op or {}, "recent": recent, "line": text.rstrip("\n")})
    out["entries"] = {"who": [[k, v] for k, v in who.items()], "items": entries}

    # どこを見るか・古いものを消す・読む
    local = base / "local" / "logs" / "packagingtool"
    shared_base = base / "共有ログ"
    active = shared_base / "packagingtool"
    for folder in (local, active, local.parent, shared_base / "PC1", shared_base / "packaging_tool" / "PC1",
                   shared_base / "packaging_tool" / "PC2"):
        folder.mkdir(parents=True, exist_ok=True)
    files = {
        active: ["packagingtool_PC1_20261230.log", "packagingtool_PC2_20261230.log", "packagingtool_PC1_20260901.log",
                 "packagingtool_エラー記録_PC1_202612.jsonl", "packagingtool_エラー記録_PC2_202612.jsonl",
                 "packagingtool_エラー記録_PC1_202411.jsonl", "packagingtool_エラー記録_PC1_202412.jsonl",
                 "packagingtool_エラー記録_PC1_202510.jsonl", "packagingtool_エラー記録_PC1_202511.jsonl",
                 "packagingtool_取り込み診断_PC1_20260930.log", "packagingtool_取り込み診断_PC1_20261001.log"],
        local: ["packagingtool_PC1_20261229.log", "packagingtool_エラー記録_PC1_202612.jsonl"],
        local.parent: ["packaging_tool_20260101.log", "エラー記録_202612.jsonl"],
        shared_base / "packaging_tool" / "PC2": ["エラー記録_202612.jsonl"],
    }
    rec = lambda ref, at, **kw: json.dumps({"ref": ref, "at": at, **kw}, ensure_ascii=False)   # noqa: E731
    bodies = {
        "packagingtool_エラー記録_PC1_202612.jsonl": "\n".join([
            rec("E1", "2026/12/30 09:00:00", message="一つ目\n続き", where="packaging_tool.a", level="ERROR",
                operation={"id": "op1", "path": "/api/lot", "method": "GET"}, detail="詳しく", recent=["a", "b"]),
            "書きかけ{", rec("E2", "2026/12/30 09:00:00", message="同じ時刻", level="WARNING", operation={"client": 1, "page": "/lot"}),
            json.dumps({"ref": "", "at": "x"}), rec("E3", "2026/12/29 10:00:00", kind="注意", operation={"job": "取り込み"},
                                                    message="パスワード", detail="token が見えた")]) + "\n",
        "packagingtool_エラー記録_PC2_202612.jsonl": rec("E9", "2026/12/30 10:00:00", message="ほかの端末") + "\n",
        "エラー記録_202612.jsonl": rec("E5", "2026/12/28 08:00:00", message="前の場所", pc="PCX") + "\r\n",
        "packagingtool_PC1_20261230.log": "2026/12/30 08:59:59 | packaging_tool.a | INFO | [op1] 操作 GET /api/lot → 200 (5ms)\n"
                                         "2026/12/30 09:00:00 | packaging_tool.a | ERROR | [op1] <E1> 一つ目\n"
                                         "2026/12/30 09:00:01 | packaging_tool.a | INFO | [op2] ほか\n",
    }
    for folder, names_ in files.items():
        for n in names_:
            (folder / n).write_text(bodies.get(n, rec("Eold-" + n[-14:-6], "2024/11/01 00:00:00")), encoding="utf-8")
    config.LOG_DIR = local
    config._active_log_dir = active
    tl.configured_text = lambda: str(shared_base)
    ln._pc_cache = "PC1"

    def places():
        return {"current": str(config.log_dir()), "default": str(config.LOG_DIR), "shared": config._active_log_dir is not None,
                "configured_base": str(tl._configured_base()) if tl._configured_base() else None, "pc": "PC1"}

    def rel(v):
        if isinstance(v, str):
            return v.replace(str(base), "<D>")
        if isinstance(v, list):
            return [rel(x) for x in v]
        if isinstance(v, dict):
            return {k: rel(x) for k, x in v.items()}
        return v
    lu.flush_logs = lambda timeout=2.0: True
    out["places"] = rel(places())
    out["sources"] = {str(e): rel([[str(s.folder), s.new, s.pc] for s in tl.sources(everyone=e)]) for e in (False, True)}
    out["records"] = rel(tl._read_records(True))
    out["records_mine"] = rel(tl._read_records(False))
    out["list"] = {q: rel([i.to_dict() for i in tl.list_errors(everyone=True, query=q)]) for q in ("", "ＰＣ２", "token", "注意", "無い")}
    out["list_limit"] = rel([i.to_dict() for i in tl.list_errors(everyone=True, limit=2)])
    found = tl.find_error("E1")
    out["find"] = rel(found)
    out["op_lines_limit"] = tl.operation_lines({"operation": {"id": "op1"}, "at": "2026/12/30 09:00:00",
                                                "_folder": str(active), "_log_pc": "PC1"}, limit=1)
    out["why"] = [tl.why_why_text(r) for r in tl._read_records(True)]
    out["prune"] = sorted(tl.prune(date(2026, 12, 30)))
    out["after_prune"] = rel(sorted(str(p.relative_to(base)) for p in base.rglob("*") if p.is_file()))

    values = [None, "", {}, [], 0, False, "短い", "長" * 130, {"password": "x", "Token": 1, "名": "あ" * 200, "深": {"a": {"b": {"c": {"d": {"e": 1}}}}}},
              list(range(25)), {"pw_old": 1, "暗証番号": 2, "ok": [1.5, None, True]}, "x" * 700, [{"secret": 1}] * 3]
    out["mask"] = [[enc(v), enc(tl.mask_input(v)), tl.describe_input(v)] for v in values]
    log_lines = [
        "2026/12/30 08:00:00 | packaging_tool.app | INFO | 起動: 版 4.10.0 / ...",
        "2026/12/30 08:00:05 | packaging_tool.app | INFO | [ab12] 操作 GET /api/lot/list?x=1 → 200 (1500ms)",
        "2026/12/30 08:00:06 | packaging_tool.app | INFO | [ab13] 操作 GET /api/lot/list → 200 (20ms)",
        "2026/12/30 08:00:07 | packaging_tool.app | INFO | [ab14] 操作 GET /api/lot/list → 200 (2500ms)",
        "2026/12/30 08:00:08 | packaging_tool.app | INFO | 断り POST /api/settings/save → 403 拒否 (3000ms)",
        "2026/12/30 08:00:09 | packaging_tool.app | INFO | [ab15] 操作 POST /selection → 200 (999ms)",
        "2026/12/30 08:10:00 | packaging_tool.app | INFO | 起動: 版 4.10.0",
        "2026/12/30 08:10:05 | packaging_tool.app | INFO | 操作 GET /report/plan → 200 (1200ms)",
        "2026/12/30 08:10:05 | packaging_tool.app | INFO | 操作 PUT /x → 200 (1200ms)",
        "壊れた行", "2026/12/30 08:10:06 | a b | INFO | 操作 GET /y → 200 (1200ms)",
        "2026/12/30 08:10:07 | packaging_tool.app | INFO | 操作 GET /api/warehouse/refresh → 200 (abcms)",
    ]
    slow_path = config.log_dir() / ln.day_log(date(2026, 12, 31), "PC1")
    slow_path.write_text("\n".join(log_lines) + "\n", encoding="utf-8")
    out["slow"] = {"lines": log_lines, "result": tl.slow_operations(date(2026, 12, 31)),
                   "result_500": tl.slow_operations(date(2026, 12, 31), threshold_ms=500, limit=2)}
    out["slow_none"] = tl.slow_operations(date(2026, 1, 1))

    # 利用者向けの記録
    ul._IDENTITY = ("u1", "PC1")
    log = ul.UserLog(max_entries=3)
    steps = []
    for text_ in ["一", "二", "三", "四", "五"]:
        log.log(text_, emphasis=text_ == "三")
        steps.append([e.text for e in log.entries])
    rl = ul.UserLog()
    rej = ul.RejectLog(rl, limit=2)
    for i in range(5):
        rej.log(f"却下{i}")
    rej.flush("却下")
    rej.flush("却下")
    out["user_log"] = {"steps": steps, "text": log.text, "last_seq": log.last_seq,
                       "since": [e.seq for e in log.entries_since(3)], "who": [e.who() for e in log.entries],
                       "rejects": [e.text for e in rl.entries]}
    return out


# ------------------------------------------------------------------
# 土5 設定・配布設定・権限・管理パスワードの照合
# ------------------------------------------------------------------
def golden_settings(many: int) -> dict:
    import sqlite3

    from packaging_tool import access_control as ac, admin_password as ap, config, distribution as dist, user_settings as us

    base = Path(tempfile.mkdtemp(prefix="pt-set-"))
    us.READ_RETRY_SEC = ()
    out: dict = {}
    # 設定ファイルの状態
    states = []
    for label, raw in (("無い", None), ("ふつう", '{"a": 1, "position": "L1"}'), ("BOM", '\ufeff{"theme": "dark"}'),
                       ("壊れた", '{"a": '), ("並び", '[1, 2]'), ("空", ''), ("数", '3')):
        path = base / f"{label}.json"
        if raw is not None:
            path.write_text(raw, encoding="utf-8")
        config.USER_CONFIG_PATH = path
        us._last_good.clear()
        st, why = us.state()
        states.append({"label": label, "raw": raw, "state": st, "head": why.split(": ")[0].replace(str(base), "<D>"),
                       "load_all": us.load_all(), "position": us.get_position(), "label_pos": us.get_position_label(),
                       "theme": us.get_theme(), "position_set": us.is_position_set(),
                       "save": us.save("x", "y") if st != "ok" else None})
    out["states"] = states
    # 保存した形(バイトまで)
    path = base / "save.json"
    config.USER_CONFIG_PATH = path
    us._last_good.clear()
    seq = []
    for key, value in (("theme", "dark"), ("position", "ｌ－１"), ("auto_import_on_start", False), ("n", 1.5),
                       ("nested", {"b": [1, None, "あ"], "a": {"x": "改行\n"}}), ("theme", "light")):
        ok = us.save(key, value)
        seq.append({"key": key, "value": value, "ok": ok, "bytes": path.read_text(encoding="utf-8"),
                    "position": us.get_position(), "theme": us.get_theme()})
    out["saves"] = seq
    out["set_theme"] = [us.set_theme("blue"), us.get_theme(), us.set_theme("dark"), us.get_theme()]
    out["canonical"] = [[v, us._canonical_position(v)] for v in ["L1", "l-1", "ＨＶＣ", "L_1", "L 1", "LVC", "その他", ""]]

    # 管理パスワード(塩は決める)
    salt = bytes(range(16))
    enc_ = ap._encode("abcd", salt)
    out["password"] = {"encoded": enc_, "fast": ap._encode("abcd", salt, 1000),
                       "matches": [[s, ap._matches("abcd", s)] for s in
                                   [enc_, enc_.replace("pbkdf2", "md5"), "壊れた", "pbkdf2$x$y$z", "pbkdf2$1000$AAEC$z",
                                    ap._encode("abce", salt, 1000), ap._encode("abcd", salt, 1000)]]}
    config.USER_CONFIG_PATH = base / "pw.json"
    us._last_good.clear()
    default = config.ADMIN_PASSWORD
    steps = [["verify", default], ["verify", "違う"], ["change", "違う", "efgh", "efgh"], ["change", default, "ab", "ab"],
             ["change", default, "efgh", "efgx"], ["change", default, default, default], ["verify", "efgh"]]
    pw_out = []
    saved_urandom = ap.os.urandom
    ap.os.urandom = lambda n: salt
    for s in steps:
        if s[0] == "verify":
            pw_out.append(ap.verify(s[1]))
        else:
            r = ap.change(s[1], s[2], s[3])
            pw_out.append([r.ok, r.message, r.reason])
    ap.os.urandom = saved_urandom
    out["password"]["steps"] = {"default_is_given": True, "steps": [[x if x != default else "<既定>" for x in s] for s in steps],
                                "results": pw_out}

    # 権限
    ac.READ_RETRY_SEC = ()
    conn = sqlite3.connect(":memory:")
    conn.execute(f'CREATE TABLE {ac.TABLE} (管理番号 INTEGER PRIMARY KEY, ログインID, PC名, 権限, 有効, 備考)')
    rows = [("u1", "", "mode:field", 1, ""), ("", "PC1", "mode:material, L-1", 1, "メモ"), ("", "", "mode:material", 1, ""),
            ("U2", "pc2", "作業長；ＬＶＣ", 1, ""), ("u3", "PC1", "HVC", 1, ""), ("", "PC9", "mode:fieId mode:materal", 1, ""),
            ("x", "PC3", "Administrator", 0, ""), ("", "PC4", "administrator", 1, ""), ("", "PC5", "other:tool ｜ 機側", 1, ""),
            (None, "PC6", None, None, None), (" u7 ", " PC7 ", " mode:field ", "1", " 前後 ")]
    for r in rows:
        conn.execute(f'INSERT INTO {ac.TABLE} (ログインID, PC名, 権限, 有効, 備考) VALUES (?,?,?,?,?)', r)
    conn.commit()
    rules = ac.load_rules(conn)
    ids = [("u1", "X"), ("U1", "PC1"), ("", "pc1"), ("u2", "PC2"), ("z", "PC2"), ("q", "PC9"), ("", "PC4"), ("a", "PC5"),
           ("u7", "pc7"), ("", ""), ("u3", "PC1")]
    ac._last_good.clear()
    per = []
    for login, pc in ids:
        ident = ac.Identity(login_id=login, pc_name=pc)
        g = ac.resolve(conn, ident)
        ls = ac.line_state(conn, ident)
        per.append({"id": [login, pc], "grant": g.to_dict(), "startup": g.startup_mode(), "lines": ac.lines(conn, ident),
                    "leader": ac.is_leader(conn, ident), "admin": ac.is_administrator(conn, ident),
                    "can_order": ac.can_order(conn, ident),
                    "line_state": {"lines": list(ls.lines), "leader": ls.leader, "admin": ls.admin, "role": ls.role,
                                   "label": ls.label(), "near_text": ls.near_text()},
                    "explain": ac.explain(g, conn), "explain_grant": ac.explain_grant(g)})
    me = ac.current_identity()
    ac.current_identity = lambda: ac.Identity(login_id="me", pc_name="MYPC")
    out["access"] = {"rows": [list(r) for r in rows], "rules": [r.to_dict() for r in rules], "per": per,
                     "registered": ac.registered_lines(conn), "problems": ac.problems(conn),
                     "typos": ac.typo_codes(rules), "foreign": ac.foreign_codes(conn),
                     "summarize": ac.summarize(["mode:material", "x", "mode:field"])}
    ac.current_identity = lambda: me
    # 表が無い・読めない
    empty = sqlite3.connect(":memory:")
    out["access"]["no_table"] = ac.resolve(empty, ac.Identity("a", "b")).to_dict()
    only_other = sqlite3.connect(":memory:")
    only_other.execute(f'CREATE TABLE {ac.TABLE} (管理番号 INTEGER PRIMARY KEY, ログインID, PC名, 権限, 有効, 備考)')
    only_other.execute(f"INSERT INTO {ac.TABLE} (ログインID, PC名, 権限, 有効) VALUES ('a', 'b', 'other:x', 1)")
    out["access"]["only_other"] = ac.resolve(only_other, ac.Identity("a", "b")).to_dict()
    # difflib と同じ近さ(乱数の言葉)
    import difflib
    rng = random.Random(55)
    words = []
    for _ in range(400 + many):
        w = list(rng.choice(["mode:field", "mode:material", "mode:fild", "mode:materia", "MODE:FIELD", "field", "x"]))
        for _ in range(rng.randrange(0, 3)):
            i = rng.randrange(len(w) + 1)
            op = rng.randrange(3)
            if op == 0:
                w.insert(i, rng.choice("abdeilmorx:"))
            elif op == 1 and i < len(w):
                del w[i]
            elif i < len(w):
                w[i] = rng.choice("abdeilmorx:")
        word = "".join(w)
        known = sorted(p.code for p in ac.permissions())
        words.append([word, [round(difflib.SequenceMatcher(None, k, word).ratio(), 12) for k in known],
                      (difflib.get_close_matches(word, known, n=1, cutoff=ac.TYPO_CUTOFF) or [None])[0]])
    out["difflib"] = words

    # 配布設定
    dist_dir = base / "配布設定"
    term = {"floor_plan": base / "端末" / "floor_plan.json", "pallet_map": base / "端末" / "pallet_map.json"}
    shipped = {"floor_plan": base / "出荷" / "floor_plan.json", "pallet_map": base / "出荷" / "pallet_map.json"}
    for p in shipped.values():
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text('{"出荷": 1}', encoding="utf-8")
    dist.DIR = dist_dir
    dist._terminal_map = lambda key: term[key]
    dist._map_source = lambda key: term[key] if term[key].exists() else shipped[key]
    dist.db.now_db_string = lambda: "2026-12-30 09:08:07"
    dist.platform.node = lambda: "配る端末"
    config.USER_CONFIG_PATH = base / "dist_user.json"
    us._last_good.clear()
    flow = []

    def snap(label, res=None):
        b = dist.read()
        flow.append({"label": label,
                     "result": None if res is None else {"ok": res.ok, "message": res.message.replace(str(base), "<D>"),
                                                         "reason": res.reason, "applied": res.applied, "kept": res.kept},
                     "bundle": None if b is None else {"settings": b.settings, "maps": sorted(b.maps), "created_at": b.created_at,
                                                       "created_on": b.created_on, "fingerprint": b.fingerprint(),
                                                       "contents": dist.summary()["contents"]},
                     "user": config.USER_CONFIG_PATH.read_text(encoding="utf-8") if config.USER_CONFIG_PATH.exists() else None,
                     "files": {str(p.relative_to(base)): p.read_text(encoding="utf-8-sig")
                               for p in sorted(base.rglob("*")) if p.is_file() and ("配布設定" in str(p) or "端末" in str(p))}})
    us.save("master_db_dir", "\\\\srv\\マスタ")
    us.save("auto_import_on_start", False)
    us.save("lot_db2_files", {"仕掛ロット": "SIKALOT2.sqlite3", "LS4": ""})
    us.save("admin_password", ap._encode("efgh", salt, 1000))
    snap("はじめ")
    snap("違うパスワード", dist.export("違う", ["master_db_dir"], []))
    snap("知らない項目", dist.export("efgh", ["x"], []))
    snap("何も選ばない", dist.export("efgh", [], []))
    snap("既定のままだけ", dist.export("efgh", ["lot_db_dir"], []))
    snap("書き出す", dist.export("efgh", ["master_db_dir", "auto_import_on_start", "lot_db2_files", "admin_password", "lot_db_dir"],
                                 ["floor_plan"]))
    # 配った先(新しい端末)で読む
    config.USER_CONFIG_PATH = base / "dist_new.json"
    us._last_good.clear()
    snap("配った先で読む", dist.apply_on_start())
    us.save("master_db_dir", "\\\\srv\\この端末で変えた")
    term["floor_plan"].write_text('{"端末で直した": 1}', encoding="utf-8")
    snap("2回目は読まない", dist.apply_on_start())
    # 書き出し直し(配る側で値を変える)
    config.USER_CONFIG_PATH = base / "dist_user.json"
    us._last_good.clear()
    us.save("auto_import_on_start", True)
    snap("書き出し直す", dist.export("efgh", ["master_db_dir", "auto_import_on_start"], ["pallet_map"]))
    config.USER_CONFIG_PATH = base / "dist_new.json"
    us._last_good.clear()
    snap("書き出し直したものを読む", dist.apply_on_start())
    snap("読み込み直す", dist.reapply("efgh"))
    (base / "dist_broken.json").write_text("{壊れ", encoding="utf-8")
    config.USER_CONFIG_PATH = base / "dist_broken.json"
    us._last_good.clear()
    snap("壊れた設定の端末", dist._apply(dist.read(), overwrite=False))
    snap("消す(違う)", dist.remove("違う"))
    config.USER_CONFIG_PATH = base / "dist_user.json"
    us._last_good.clear()
    snap("消す", dist.remove("efgh"))
    # JSON の読めない理由(Python の json と同じ文・位置。trailing comma は 3.12 と 3.13 で文が違うので入れない)
    bad = ["", " ", "{", '{"a"', '{"a" 1}', '{"a": }', '{"a": 1 "b"}', "[1 2]", "[", "tru", "nul", '"abc', '"a\\x"', '"a\\u12"',
           '"a\tb"', "1 2", "01", "-", "1.", '{"a": 1}x', "\n\n  {壊れ", "{'a': 1}", "[1, {]", '{"k": [1, 2, {"x": tru}]}',
           "\ufeff{}", "NaN", "-Infinity", "[-]", "1e", "1e+", '"\x1f"', '{"a":1}\n\n x']
    msgs = []
    for b_ in bad:
        try:
            json.loads(b_)
            msgs.append([b_, None])
        except ValueError as exc:
            msgs.append([b_, str(exc)])
    out["json_errors"] = msgs
    out["dist"] = {"flow": flow,
                   "show": [[enc(v), dist._show(v)] for v in [True, False, "", "x", 0, 1.5, None, {}, {"a": "1", "b": 2},
                                                               [1, "a"], {"a": {"b": "c"}}]]}
    return out


# 土6 共有DBへの書き込みの守り(送る表の決まり・守りの文言。送る動きは tools/writeback_check.py で Python 版と並べる)
def golden_writeback(many: int) -> dict:
    from packaging_tool import outbox_sync as ob, shared_link, sync_writeback as sw

    specs = []
    for s in sw.WRITEBACK_SPECS:
        specs.append({"sqlite_table": s.sqlite_table, "access_table": s.access_table, "key_column": s.key_column,
                      "op_id_column": s.op_id_column, "use_op_id_guard": s.use_op_id_guard, "mark_columns": list(s.mark_columns),
                      "mark_pending": s.mark_pending, "source_key": s.source_key, "mark_blockers": [list(b) for b in s.mark_blockers],
                      "unique_column": s.unique_column, "match_columns": list(s.match_columns), "on_insert": s.on_insert is not None,
                      "optional_columns": list(s.optional_columns), "number_column": s.number_column,
                      "identity_columns": list(s.identity_columns), "local_columns": list(s.local_columns),
                      "origin_column": s.origin_column, "unmark": list(s.unmark),
                      "index": ob.index_name_for(s), "identity_index": ob.identity_index_name(s),
                      "ddl": sw.SHARED_TABLE_DDL.get(s.access_table)})
    consts = [ob.SYNC_LOG_TABLE, ob.SYNC_SENDING, ob.SYNC_DONE, ob.STALE_CLAIM_MINUTES, ob.DEFAULT_OP_ID_COLUMN,
              ob.ORIGIN_LOCAL, ob.ORIGIN_IMPORTED, ob.UNMARK_PREFIX, sw.ORIGIN_COLUMN, shared_link.TABLE]
    added = {k: [list(c) for c in v] for k, v in sw.SHARED_ADDED_COLUMNS.items()}
    states = []
    for kw in ({"error": "壊れた"}, {"has_column": False}, {"has_column": True, "blanks": 3},
               {"has_column": True, "blanks": 1}, {"has_column": True, "has_index": True, "has_identity_index": False,
                                                   "identity_columns": ("発注キー",), "identity_dupes": 2},
               {"has_column": True, "has_index": True, "has_identity_index": False, "identity_columns": ("a", "b")},
               {"has_column": True, "has_index": True, "has_identity_index": False, "identity_missing": ("a",)},
               {"has_column": True, "has_index": True}):
        st = ob.GuardState(table="表", **kw)
        states.append([{k: (list(v) if isinstance(v, tuple) else v) for k, v in kw.items()}, st.ok, st.why()])
    places = [["//srv/share/a.db", "//SRV/share/./a.db"], ["/x/y/../a.db", "/x/a.db"], ["a/b", "a//b/"], ["/a", "//a"],
              ["../a", "a"], ["", "."], ["/a/b", "/A/B"], ["x/../../y", "../y"]]
    links = []
    for prev, pending in ((None, 0), ("/x/a.db", 0), ("/x/b.db", 0), ("/x/b.db", 3)):
        lk = shared_link.Link(current="/x/a.db", previous=prev, pending=pending)
        links.append([prev, pending, lk.blocked, lk.why()])
    return {"specs": specs, "consts": consts, "added": added, "states": states,
            "same_place": [[a, b, shared_link.same_place(a, b)] for a, b in places], "links": links}


# 業10 メモ(`app/routes/memo.py` の API を Flask の試験用の口で流し、答えの本文と手元DB を記録する)
MEMO_STEPS = [
    # (方法, 経路, 本文(JSON の文字。None は本文なし), Content-Type, いまの日時)
    ("GET", "/api/memo/sheets", None, None, "2026-12-01 09:00:00"),
    ("POST", "/api/memo/sheets", '{"name": "  発注 /メモ[1]  "}', "application/json", "2026-12-01 09:01:00"),
    ("POST", "/api/memo/sheets", '{}', "application/json", "2026-12-01 09:02:00"),
    ("POST", "/api/memo/sheets", '{"name": "発注 メモ1"}', "application/json", "2026-12-01 09:02:30"),
    ("POST", "/api/memo/sheets", '{"name": "' + "長" * 40 + '"}', "application/json", "2026-12-01 09:03:00"),
    ("POST", "/api/memo/sheets", '{"name": "   "}', "application/json", "2026-12-01 09:03:30"),
    ("POST", "/api/memo/sheets", '{"name": 5}', "application/json", "2026-12-01 09:03:40"),
    ("POST", "/api/memo/sheets", 'name=x', "application/x-www-form-urlencoded", "2026-12-01 09:03:50"),
    ("POST", "/api/memo/sheets", '{壊れた', "application/json", "2026-12-01 09:03:55"),
    ("GET", "/api/memo/sheets/1", None, None, "2026-12-01 09:04:00"),
    ("GET", "/api/memo/sheets/999", None, None, "2026-12-01 09:04:10"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 1, "ops": [{"op": "cells", "cells": [{"r": 0, "c": 0, "v": "品名", "f": {"b": true, "bg": "#ff0", "x": 1, "i": 0, "color": ""}}, {"r": 2, "c": 3, "v": 12}, {"r": 4, "c": 1, "v": 1.5}, {"r": 5, "c": 2, "v": true, "f": {"align": "' + "x" * 41 + '", "wrap": 1}}]}]}', "application/json", "2026-12-01 09:05:00"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 2, "ops": [{"op": "cells", "cells": [{"r": 2, "c": 3, "v": ""}]}, {"op": "size", "col_widths": {"1": 150, "03": 1, "x": 5, "2": "9000"}, "row_heights": {"1": 40}}]}', "application/json", "2026-12-01 09:06:00"),
    # 別の窓: 古い版で違うセル → 重ねる / 同じセル → ぶつかる / 行の足し引き → ぶつかる
    ("POST", "/api/memo/sheets/1/save", '{"rev": 1, "ops": [{"op": "cells", "cells": [{"r": 9, "c": 9, "v": "別"}]}]}', "application/json", "2026-12-01 09:07:00"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 1, "ops": [{"op": "cells", "cells": [{"r": 0, "c": 0, "v": "上書き"}, {"r": 2, "c": 3, "v": "x"}]}]}', "application/json", "2026-12-01 09:07:30"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 1, "ops": [{"op": "insert_rows", "at": 0, "n": 1}]}', "application/json", "2026-12-01 09:07:40"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": "4", "ops": [{"op": "insert_rows", "at": 1, "n": 2}, {"op": "insert_cols", "at": 0, "n": 1}]}', "application/json", "2026-12-01 09:08:00"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 5, "ops": [{"op": "delete_rows", "at": 0, "n": 1}, {"op": "delete_cols", "at": 2, "n": 1}]}', "application/json", "2026-12-01 09:08:30"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 6, "ops": [{"op": "insert_cols", "at": 0, "n": 9999}]}', "application/json", "2026-12-01 09:09:00"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 6, "ops": [{"op": "size", "rows": "7", "cols": 0}]}', "application/json", "2026-12-01 09:09:10"),
    # 読めない内容は何も書かない
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": "cells", "cells": [{"r": 0, "c": 0, "v": "a"}, {"r": "x", "c": 0, "v": "b"}]}]}', "application/json", "2026-12-01 09:10:00"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": "cells", "cells": [{"r": 0, "c": 0, "v": "a"}, {"c": 0, "v": "b"}]}]}', "application/json", "2026-12-01 09:10:10"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": "cells", "cells": [{"r": 20000, "c": 0, "v": "a"}]}]}', "application/json", "2026-12-01 09:10:20"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": "cells", "cells": [{"r": 0, "c": 0, "v": "' + "あ" * 32768 + '"}]}]}', "application/json", "2026-12-01 09:10:30"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": "cells", "cells": "ab"}]}', "application/json", "2026-12-01 09:10:40"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": "cells", "cells": 5}]}', "application/json", "2026-12-01 09:10:45"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [5]}', "application/json", "2026-12-01 09:10:50"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": "fly"}]}', "application/json", "2026-12-01 09:10:55"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": ["a"]}]}', "application/json", "2026-12-01 09:10:56"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": "size", "col_widths": [1]}]}', "application/json", "2026-12-01 09:10:57"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": "insert_rows", "at": "x"}]}', "application/json", "2026-12-01 09:10:58"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": "x", "ops": []}', "application/json", "2026-12-01 09:10:59"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": {}}', "application/json", "2026-12-01 09:11:00"),
    ("POST", "/api/memo/sheets/1/save", '{"rev": 7, "ops": [{"op": "cells", "cells": [{"r": 1, "c": 1, "v": [1, "a"], "f": {"bt": 1.5}}, {"r": 3, "c": 0, "v": {"k": null}}]}]}', "application/json", "2026-12-01 09:11:30"),
    ("POST", "/api/memo/sheets/1/rename", '{"name": "発注 メモ1"}', "application/json", "2026-12-01 09:12:00"),
    ("POST", "/api/memo/sheets/1/rename", '{"name": "朝の:メモ"}', "application/json", "2026-12-01 09:12:10"),
    ("POST", "/api/memo/sheets/1/rename", '{}', "application/json", "2026-12-01 09:12:20"),
    ("POST", "/api/memo/sheets/1/duplicate", '{}', "application/json", "2026-12-01 09:13:00"),
    ("POST", "/api/memo/sheets/1/duplicate", '{}', "application/json", "2026-12-01 09:13:10"),
    ("POST", "/api/memo/sheets/3/move", '{"to": 0}', "application/json", "2026-12-01 09:14:00"),
    ("POST", "/api/memo/sheets/3/move", '{"to": 99}', "application/json", "2026-12-01 09:14:10"),
    ("POST", "/api/memo/sheets/999/move", '{"to": 1}', "application/json", "2026-12-01 09:14:20"),
    ("POST", "/api/memo/sheets/2/delete", '{}', "application/json", "2026-12-01 09:15:00"),
    ("POST", "/api/memo/sheets/3/delete", '{}', "application/json", "2026-12-03 09:15:00"),
    ("POST", "/api/memo/sheets/2/restore", '{}', "application/json", "2026-12-04 09:00:00"),
    ("POST", "/api/memo/sheets/2/restore", '{}', "application/json", "2026-12-04 09:00:10"),
    ("POST", "/api/memo/sheets/4/delete", '{}', "application/json", "2026-12-05 09:00:00"),
    # 30日を過ぎた分は消える
    ("POST", "/api/memo/sheets/5/delete", '{}', "application/json", "2027-01-03 10:00:00"),
    ("GET", "/api/memo/sheets", None, None, "2027-01-03 10:01:00"),
    ("POST", "/api/memo/sheets/1/fly", '{}', "application/json", "2027-01-03 10:02:00"),
    ("POST", "/api/memo/sheets/999/save", '{"rev": 1, "ops": []}', "application/json", "2027-01-03 10:02:10"),
]


def memo_dump(conn) -> dict:
    return {"sheets": [list(r) for r in conn.execute('SELECT * FROM "メモシート" ORDER BY シートID')],
            "cells": [list(r) for r in conn.execute('SELECT * FROM "メモセル" ORDER BY シートID, 行, 列')]}


def golden_memo(many: int) -> dict:
    import datetime as _dt
    import sqlite3

    from app.routes import memo as routes
    from packaging_tool import db, memo_store
    from tests import _web

    base = Path(tempfile.mkdtemp(prefix="pt-memo-"))
    conn = sqlite3.connect(str(base / "手元.db"))
    conn.row_factory = sqlite3.Row
    db.apply_schema(conn)
    for t in ("メモシート", "メモセル"):
        conn.execute(f'DELETE FROM "{t}"')
    conn.execute("DELETE FROM sqlite_sequence WHERE name = 'メモシート'")
    conn.commit()
    real_db, real_now, real_dt = routes.get_db, memo_store.now_db_string, memo_store.datetime
    routes.get_db = lambda: conn
    client = _web.make_client("field")
    steps = []
    try:
        for method, path, body, ctype, now in MEMO_STEPS:
            moment = _dt.datetime.strptime(now, "%Y-%m-%d %H:%M:%S")

            class Fixed(_dt.datetime):
                @classmethod
                def now(cls, tz=None):
                    return moment
            memo_store.now_db_string = lambda now=now: now
            memo_store.datetime = Fixed
            headers = dict(_web.auth())
            if ctype:
                headers["Content-Type"] = ctype
            data = body.encode("utf-8") if body is not None else None
            r = client.open(path, method=method, data=data, headers=headers)
            text = r.get_data(as_text=True)
            steps.append({"method": method, "path": path, "body": body, "content_type": ctype or "", "now": now,
                          "status": r.status_code, "reply": text if r.status_code != 500 else None,
                          "db": memo_dump(conn)})
    finally:
        routes.get_db, memo_store.now_db_string, memo_store.datetime = real_db, real_now, real_dt
        conn.close()
    return {"steps": steps}


# 業9 包装仕様書(試験用の閲覧システムを立て、`app/routes/spec_sheet.py` の API を流す)
SPEC_SERVER = {
    # 道 → (状態番号, 頭, 中身)
    "/spec/P001": (200, [["Content-Type", "image/png"]], "89504e470d0a1a0a" + "00" * 40),
    "/spec/P002": (200, [["Content-Type", "application/pdf; charset=binary"]], "255044462d312e34"),
    "/spec/P003": (404, [["Content-Type", "text/html"]], "3c703e"),
    "/spec/P004": (401, [], ""),
    "/spec/P005": (403, [], ""),
    "/spec/P006": (500, [], ""),
    "/spec/P007": (200, [["Content-Type", "text/html; charset=utf-8"]], "3c68746d6c3e"),
    "/spec/P008": (302, [["Location", "/spec/P001"]], ""),
    "/spec/P009": (200, [["Content-Type", "image/jpeg"]], "ff" * 1500),
    "/spec/P010": (200, [], "89504e47"),
    "/spec/P011": (302, [["Location", "/spec/P011"]], ""),
    "/spec/P012": (200, [["Content-Type", "image/gif"], ["Transfer-Encoding", "chunked"]], "chunked:474946383961"),
}
SPEC_MAX_BYTES = 1000
SPEC_STEPS = [
    # (ひな形の種類, 方法, 経路)。ひな形: unset / server / refused / dns / ftp
    ("unset", "GET", "/api/spec-sheet/P001"),
    ("server", "GET", "/api/spec-sheet/x-y"),
    ("server", "GET", "/api/spec-sheet/ABCDEFGHIJKLM"),
    ("server", "POST", "/api/spec-sheet/x-y/refresh"),
    ("server", "GET", "/api/spec-sheet/x%2Dy/image"),
    ("server", "GET", "/api/spec-sheet/P001/image"),
] + [("server", "GET", f"/api/spec-sheet/P{n:03d}") for n in range(1, 13)] + [
    ("server", "GET", "/api/spec-sheet/P001/image"),
    ("server", "GET", "/api/spec-sheet/P002/image"),
    ("server", "GET", "/api/spec-sheet/P012/image"),
    ("server", "GET", "/api/spec-sheet/P003"),
    ("server", "POST", "/api/spec-sheet/P003/refresh"),
    ("server", "POST", "/api/spec-sheet/P001/refresh"),
    ("refused", "GET", "/api/spec-sheet/R001"),
    ("dns", "GET", "/api/spec-sheet/D001"),
    ("ftp", "GET", "/api/spec-sheet/F001"),
    ("unset", "GET", "/api/spec-sheet/P001"),
]


def spec_body(text: str) -> tuple[bytes, bool]:
    if text.startswith("chunked:"):
        return bytes.fromhex(text[8:]), True
    return bytes.fromhex(text), False


def spec_server():
    import http.server
    import threading

    class H(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *a):
            pass

        def do_GET(self):
            srv.open.wait(30)
            threading.Event().wait(srv.delay)
            status, headers, body = SPEC_SERVER.get(self.path, (404, [], ""))
            data, chunked = spec_body(body)
            self.send_response(status)
            for k, v in headers:
                self.send_header(k, v)
            if not chunked:
                self.send_header("Content-Length", str(len(data)))
            self.send_header("Connection", "close")
            self.end_headers()
            if chunked:
                self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n0\r\n\r\n")
            else:
                self.wfile.write(data)

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    srv.open = threading.Event()                     # 下ろしているあいだは返さない
    srv.open.set()
    srv.delay = 0.0
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv


def spec_template(kind: str, port: int, closed: int) -> str:
    return {"unset": "", "server": f"http://127.0.0.1:{port}/spec/{{no}}", "refused": f"http://127.0.0.1:{closed}/spec/{{no}}",
            "dns": "http://nohost.invalid/spec/{no}", "ftp": "ftp://x/{no}"}[kind]


def spec_mask(text: str, port: int, closed: int) -> str:
    import re
    text = text.replace(f":{port}/", ":<port>/").replace(f":{closed}/", ":<closed>/")
    return re.sub(r'"fetched_at":(?!0\.0[,}])[0-9.e+]+', '"fetched_at":"<時刻>"', text)


_HELD: list = []


def free_port() -> int:
    """だれも待ち受けていないポート。**取ったまま返さない**(返すと、同時に走る別の試験が同じ番号で待ち受けて、つながってしまう)。"""
    import socket
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    _HELD.append(s)
    return s.getsockname()[1]


def golden_spec(many: int) -> dict:
    import time as _time

    from packaging_tool import app_config, spec_sheet, user_settings
    from tests import _web

    shutil.rmtree(app_config.local_dir("cache") / "spec", ignore_errors=True)
    spec_sheet.reset_fetcher()
    real_max = spec_sheet.MAX_BYTES
    spec_sheet.MAX_BYTES = SPEC_MAX_BYTES
    srv = spec_server()
    port, closed = srv.server_address[1], free_port()
    client = _web.make_client("field")
    steps = []
    try:
        for kind, method, path in SPEC_STEPS:
            user_settings.save("spec_sheet_url", spec_template(kind, port, closed))
            if method == "POST":                     # 取り直す: 答えを受け取るまで返さない(先に取り終わると答えが変わる)
                srv.open.clear()
            r = client.open(path, method=method, headers=_web.auth())
            srv.open.set()
            fetcher = spec_sheet.get_fetcher()
            end = _time.time() + 30
            while fetcher._running and _time.time() < end:
                _time.sleep(0.02)
            if method == "GET" and not path.endswith("/image"):
                r = client.open(path, method=method, headers=_web.auth())    # 取り終わってからの答え
            ctype = r.headers.get("Content-Type", "")
            if ctype.startswith("application/json"):
                body = spec_mask(r.get_data(as_text=True), port, closed)
            else:
                body = r.get_data().hex()
            steps.append({"kind": kind, "method": method, "path": path, "status": r.status_code, "content_type": ctype,
                          "disposition": r.headers.get("Content-Disposition", ""), "csp": r.headers.get("Content-Security-Policy", ""),
                          "body": body})
    finally:
        spec_sheet.MAX_BYTES = real_max
        srv.shutdown()
        user_settings.save("spec_sheet_url", "")
        spec_sheet.reset_fetcher()
    return {"server": SPEC_SERVER, "max_bytes": SPEC_MAX_BYTES, "steps": steps}


# 業11 の部品(日報の明細の読み方・終わった判定。`nippou_done.read_rows`・`finished_after`)
NIPPOU_SQL = {
    "ふつう": [
        'CREATE TABLE "T_日報明細_1P" (報告日, 直, 頁, 行番号, LOT, KZ, KH, SZ, SH, MAI)',
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026/12/03', 1, 1, 1, 'ａ１２３', '1.5', '', '', '', '')",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026/12/03', 1, 1, 2, 'A123', '', '', '', '', '')",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026-12-03 00:00:00', '１', '2', 1, 'B200', '', '', '3', '', '')",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026/12/2', 2, 1, 1, 'C300', '', '', '', '', ' ')",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026/12/04', 1, 3, 5, '  ', 'x', '', '', '', '')",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026/12/04', 1, 3, 6, NULL, 'x', '', '', '', '')",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026/12/04', 1, 4, 1, 'D400', NULL, '', NULL, '', 2)",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026/12/04', 1, 4, 2, 'A123', '', '', '', '', '')",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026/12/05', 2.0, 1, 1, 'E500', 'y', '', '', '', '')",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('20261205', 1, 1, 1, 'F600', 'y', '', '', '', '')",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026-123-4', 1, 1, 1, 'G700', 'y', '', '', '', '')",
        "INSERT INTO \"T_日報明細_1P\" VALUES ('2026/12/05', 1, '第2頁', '7行', 'h800', 'y', '', '', '', '')",
        'CREATE TABLE "T_日報ヘッダー_1P" (報告日, 直, 頁, テスト)',
        "INSERT INTO \"T_日報ヘッダー_1P\" VALUES ('2026/12/04', '1', 3, 'テスト')",
        "INSERT INTO \"T_日報ヘッダー_1P\" VALUES ('2026/12/05', 2, 1, '')",
        'CREATE TABLE "T_日報明細_2P" (報告日, 直, ページ, 行番号, LOT, MAI)',
        "INSERT INTO \"T_日報明細_2P\" VALUES ('2026/12/03', 1, 1, 1, 'X1', 1)",
        "INSERT INTO \"T_日報明細_2P\" VALUES ('2026/12/03', 1, 1, 2, 'X2', NULL)",
        'CREATE TABLE "T_日報ヘッダー_2P" (報告日, 直, ページ)',
        'CREATE TABLE "T_日報明細_3P" (報告日, 直, 行番号, LOT)',
        'CREATE TABLE "T_日報明細_4P" (報告日, 直, 頁, 行番号)',
    ],
}
NIPPOU_ASKS = [("1P", "2026-12-01"), ("1P", "2026-12-04"), ("1P", ""), ("2P", "2026-12-01"), ("3P", ""), ("4P", ""), ("5P", "")]
NIPPOU_LOTS = ["A123", "ａ１２３", "B200", "C300", "D400", "E500", "X1", "X2", "Z9", " a123 "]


def golden_nippou(many: int) -> dict:
    import sqlite3

    from packaging_tool import nippou_done as nd, source_db

    base = Path(tempfile.mkdtemp(prefix="pt-nippou-"))
    out = {"sql": NIPPOU_SQL, "asks": []}
    for name, sqls in NIPPOU_SQL.items():
        path = base / f"{name}.sqlite3"
        conn = sqlite3.connect(str(path))
        for s in sqls:
            conn.execute(s)
        conn.commit()
        conn.close()
        for line, since in NIPPOU_ASKS:
            try:
                rows = nd.read_rows(path, line, since)
            except source_db.SourceError as exc:
                out["asks"].append({"file": name, "line": line, "since": since, "error": str(exc)})
                continue
            item = {"file": name, "line": line, "since": since,
                    "rows": [[list(r.key), r.lot, r.worked, r.where] for r in rows], "after": {}}
            for lot in NIPPOU_LOTS:
                hit = nd.finished_after(rows, lot)
                item["after"][lot] = None if hit is None else [hit[0].where, hit[1].lot, hit[1].where]
            out["asks"].append(item)
    return out


# 業8 の部品: 発注コメント(`order_comments`)。手元DB に発注とコメントを置き、書く・開く・まとめて既読・まとめ を流す
COMMENT_ORDERS = [
    # (管理番号, 発注キー, 取込元管理番号, 確認済み, 取り消し済)
    (1, "K-1", None, None, None),
    (2, "", 7, None, None),
    (3, "", None, None, None),
    (4, "K-4", None, "1", None),
    (5, " K-5 ", None, None, "1"),
    (6, "", "0", None, None),
    (7, "", 12.0, None, None),
]
COMMENT_STEPS = [
    # (何を, 引数)。端末・側は ("PC1", "現場") など
    ("add", 1, "  最初の\tコメント\r\n です ", "PC1", "現場"),
    ("add", 1, "倉庫から", "SOUKO-1", "倉庫"),
    ("add", 1, "", "PC1", "現場"),
    ("add", 1, "長" * 301, "PC1", "現場"),
    ("add", 99, "無い発注", "PC1", "現場"),
    ("add", 3, "鍵が無い", "PC1", "現場"),
    ("add", 4, "確認済み", "PC1", "現場"),
    ("add", 5, "取消済み", "PC1", "現場"),
    ("add", 2, "取込元の番号で結ぶ", "pc1", "倉庫"),
    ("add", 7, "小数の番号", "PC2", "現場"),
    ("list", 1, "", "PC1", "現場"),
    ("list", 1, "", "pc1", "倉庫"),
    ("read", 1, "", "pc1", ""),
    ("read", 1, "", "PC1", "現場"),
    ("read", 1, "", "SOUKO-1", "倉庫"),
    ("read", 1, "", "SOUKO-1", "倉庫"),
    ("read", 1, "", "SOUKO-2", "倉庫"),
    ("list", 1, "", "PC1", "現場"),
    ("summary", 0, "", "PC1", "現場"),
    ("summary", 0, "", "SOUKO-1", "倉庫"),
    ("summary", 0, "", "PC9", ""),
    ("all", 0, "", "PC9", "倉庫"),
    ("all", 0, "", "PC9", "倉庫"),
    ("list", 2, "", "PC9", "倉庫"),
    ("list", 99, "", "PC1", "現場"),
    ("read", 3, "", "PC1", "現場"),
]


def golden_comments(many: int) -> dict:
    import sqlite3

    from packaging_tool import db, order_comments as oc

    conn = sqlite3.connect(":memory:")
    conn.row_factory = sqlite3.Row
    db.apply_schema(conn)
    for row in COMMENT_ORDERS:
        conn.execute('INSERT INTO "資材パレット注文管理" (管理番号, 登録日時, LotNo, 品名, 発注コード, 単位, 厚, 幅, 丈, 発注キー, 取込元管理番号, 確認済み, 取り消し済)'
                     " VALUES (?, 'x', 'L', '品', 'C', '枚', 1, 1, 1, ?, ?, ?, ?)", row)
    conn.commit()
    ids = iter(f"c{i:031x}" for i in range(1000))
    real_uuid, real_now = oc.uuid.uuid4, oc.db.now_db_string

    class U:
        def __init__(self):
            self.hex = next(ids)
    steps = []
    try:
        oc.uuid.uuid4 = U
        for i, (what, mgr, text, term, side) in enumerate(COMMENT_STEPS):
            now = f"2026/12/{1 + i // 10:02d} 09:{i:02d}:00"
            oc.db.now_db_string = lambda now=now: now
            if what == "add":
                r = oc.add(conn, mgr, text, terminal=term, side=side)
                got = {"ok": r.ok, "message": r.message, "comments": [oc.to_dict(c) for c in r.comments]}
            elif what == "list":
                got = [oc.to_dict(c) for c in oc.comments_for(conn, mgr, terminal=term, side=side)]
            elif what == "read":
                got = oc.mark_read(conn, mgr, terminal=term, side=side)
            elif what == "all":
                got = oc.mark_all_read(conn, terminal=term, side=side)
            else:
                got = {k: vars(v) for k, v in oc.summaries(conn, terminal=term, side=side).items()}
            dump = {t: [list(r) for r in conn.execute(f'SELECT * FROM "{t}" ORDER BY rowid')]
                    for t in ("発注コメント", "発注コメント既読", "発注コメント閲覧")}
            steps.append({"what": what, "mgr": mgr, "text": text, "terminal": term, "side": side, "now": now,
                          "got": got, "db": dump})
    finally:
        oc.uuid.uuid4, oc.db.now_db_string = real_uuid, real_now
    return {"orders": COMMENT_ORDERS, "steps": steps}


# 業8 の部品: 発注・引当・切断依頼・CSV を、手元DB の上で順に流す(手で選んだ場面 + 乱数の操作)
WH_TABLES = ("資材パレット注文管理", "パレット在庫引当", "切断依頼", "切断依頼状態", "発注コメント")


def wh_steps(count: int) -> list:
    import random
    rnd = random.Random(8)
    base = {"lot_no": "L1", "hinmei": "木製パレット 1100x1100", "hatchu_code": "C1", "tani": "台", "atu": "1.5", "haba": "1100", "take": 1100.0, "hatchu_suu": 2}
    bad = [{}, {"lot_no": "", "hinmei": "x"}, {**base, "lot_no": "tst0001"}, {**base, "lot_no": "TST12345"}, {**base, "hatchu_code": "---"},
           {**base, "hatchu_code": ""}, {**base, "atu": "x"}, {**base, "haba": None}, {**base, "take": "1,100"}, {**base, "hatchu_suu": "1.5"},
           {**base, "hatchu_suu": None}, {**base, "hatchu_suu": 0}, {**base, "hatchu_suu": 0, "stock_used": True}, {**base, "hatchu_suu": -1},
           {**base, "hatchu_suu": " ３ "}, {**base, "hatchu_suu": 2.9}, {**base, "is_ex_order": True, "hatchu_code": "", "hatchu_suu": None, "hinmei": "EX"},
           {**base, "lot_no": " L\t2\r\n", "nounyusaki": "東京\n本社", "zaisitu": "5", "haba": "1100.5"}]
    steps = [["create", [b], "PC1"] for b in bad] + [["create", [], "PC1"], ["create", [base, bad[6]], "PC1"], ["create", [base, {**base, "hinmei": "松板"}], "pc1 "]]
    steps += [["stock", p, w, l, n] for p, w, l, n in (("A1", 1100, 1100, 5), (" a1 ", 1100, 1100, 1), ("B2", 1100, 1100, 2), ("C3", 1100, 1100, 0), ("D4", 1200, 1000, 9), ("", 1100, 1100, 9))]
    steps += [["offer", "1100", 1100.0, 4], ["offer", "x", 1, 1], ["offer", 1200, 1000, 20],
              ["reserve_order", {**base, "hatchu_suu": 1}, 4], ["offer", 1100, 1100, 9], ["consume", 1100, "1100", " b2", 1], ["consume", 1100, 1100, "A1", 99], ["consume", 9, 9, "A1", 1]]
    steps += [["create", [{**base, "juchu_no": a, "lot_orders": b, "lot_no": " L/1 あ"}], "PC2"] for a, b in
              (("M1", "M1"), ("M1・Z2", "M1・Z2"), ("M1", "M1・Z2・Q3"), ("M1・Z2", "M1・Z2・Q3"))] + [["synced"], ["view", "", "", True, "PC2", False]]
    rep = {"title": "切断依頼書 \"甲\"", "sheets": ["<td contenteditable=\"true\">1</td>", "二枚目"], "margin_mm": 8, "extra_css": "a{}"}
    steps += [["cut_send", rep, "TST0002", "x", "PC1", False, False], ["cut_report", 0], ["cut_report", -1]]
    for _ in range(count):
        term = rnd.choice(["PC1", "pc1", "PC2", "SOUKO"])
        what = rnd.choice(["create", "confirm", "cancel", "unconfirm", "already", "list", "again", "cut_send", "cut_send", "cut_mark", "cut_mark", "cut_list", "reserve_order", "consume", "waiting", "sync", "view", "view"])
        lot = f"L{rnd.randrange(4)}"
        if what == "create":
            steps.append([what, [{**base, "lot_no": lot, "hinmei": rnd.choice(["松板", "パレット 900 X 1800.5", "角材", "P ９００×1200", "1.2.3x4", "x5", "EX"]),
                                  "hatchu_code": rnd.choice(["C1", "058901", "C\"2"]), "tani": rnd.choice(["台", "枚"]), "hatchu_suu": rnd.randrange(1, 20)}], term])
        elif what in ("confirm", "cancel", "unconfirm", "again"):
            steps.append([what, rnd.randrange(1, 30), term])
        elif what == "already":
            steps.append([what, rnd.choice([lot, "", " L1 "])])
        elif what == "list":
            steps.append([what, rnd.choice(["", "松", "L1", "%"]), rnd.choice(["", "today", "week", "month"]), rnd.random() < .5])
        elif what == "cut_send":
            steps.append([what, rep, lot, "要約", term, rnd.random() < .4, rnd.random() < .4])
        elif what == "cut_mark":
            steps.append([what, rnd.randrange(0, 20), rnd.choice(["受け取った", "切った", "取り消し", "変な状態"]), term, rnd.choice(["現場", "倉庫"])])
        elif what == "cut_list":
            steps.append([what, lot, term, rnd.random() < .5])
        elif what == "reserve_order":
            steps.append([what, {**base, "lot_no": lot}, rnd.randrange(1, 3)])
        elif what == "view":
            steps.append([what, rnd.choice(["", " 松", "L1"]), rnd.choice(["", "変"]), rnd.random() < .5, term, rnd.random() < .5])
        elif what == "consume":
            steps.append([what, 1100, 1100, rnd.choice(["A1", "B2"]), rnd.randrange(1, 3)])
        elif what == "sync":                       # 切断依頼の送信済み(unsent に出なくなる)・遅れて届いた取り消し
            steps.append([what, rnd.randrange(0, 20), rnd.choice(["取り消し", "切った"]), term])
        else:
            steps.append([what])
    # CSV: 変な日時・数・取り消しを混ぜてから
    steps += [["raw", "2026/12/03 9:00", "木 1100x900", "2.5", "1"], ["raw", "2026-12-04", "木 1100x900", "0.1", "1"], ["raw", "2026-12-04", "木 1100x900", "0.2", "1"],
              ["raw", "変", "x", "1", "1"], ["raw", None, "x", "1", "1"], ["raw", "2026-12-05 00:00:00", "箱, \"大\"\n", "0", "1"], ["raw", "2026-12-05", "箱, \"大\"", "3", "1"]]
    for kind, a, b in (("summary", "2026-01-01", "2027-12-31"), ("rows", "2026-1-1", "2027-12-31"), ("rows", "2026-12-04", "2026-12-04"), ("x", "2026-12-04", "2026-12-04"),
                       ("rows", "2026-12-05", "2026-12-04"), ("rows", "2026-02-30", "2026-12-04")):
        steps.append(["csv", kind, a, b])
    return steps


def golden_warehouse(many: int) -> dict:
    import datetime as _dt
    import sqlite3
    import uuid

    from packaging_tool import cut_requests as cr, db, order_export as oe, printing, stock_reserve as sr, warehouse_service as ws

    from packaging_tool.presenters import warehouse as pw
    static = warehouse_view_data()["static"]

    conn = sqlite3.connect(":memory:")
    conn.row_factory = sqlite3.Row
    db.apply_schema(conn)
    base = Path(tempfile.mkdtemp(prefix="pt-wh-"))
    real_terminal = ws.this_terminal
    ids = iter(f"{i:032x}" for i in range(100000))
    real = uuid.uuid4, db.now_db_string, oe.datetime

    class U:
        def __init__(self):
            self.hex = next(ids)

    class Fixed(_dt.datetime):
        @classmethod
        def now(cls, tz=None):
            return cls(2026, 12, 31, 23, 59, 1)
    out, last, steps, cuts = [], {}, wh_steps(many // 10 or 400), []
    act = lambda r: [r.ok, r.message]             # noqa: E731
    wait = lambda: [[w.order_key, w.lot_no, w.width, w.length, w.position, w.count, w.since] for w in sr.waiting(conn)]  # noqa: E731
    try:
        uuid.uuid4, oe.datetime = U, Fixed
        for i, s in enumerate(steps):
            now = f"2026-12-{1 + i // 60 % 28:02d} 09:{i % 60:02d}:00"
            db.now_db_string = lambda now=now: now
            k = s[0]
            if k == "create":
                r = ws.create_orders(conn, s[1], terminal=s[2])
                got = [r.ok, r.message, r.mgr_nos]
            elif k == "synced":                   # ここまでを送り済みに(一覧の「未送信」が消える)
                from packaging_tool import outbox_sync, sync_writeback
                outbox_sync.ensure_sync_table(conn)
                with conn:
                    outbox_sync.record_all_sent(conn, sync_writeback.WRITEBACK_SPECS[0])
                got = None
            elif k == "stock":
                conn.execute("INSERT INTO PalletMaster (位置, 幅, 丈, 在庫数, 更新日時) VALUES (?, ?, ?, ?, 'x')", s[1:])
                conn.commit()
                got = None
            elif k == "offer":
                o = sr.offer(conn, s[1], s[2])
                takes = sr.plan(o, s[3])
                got = [o.to_dict(), sr.describe(takes), sr.comment_text(s[1], s[2], takes, before=s[3], after=0)]
            elif k == "reserve_order":
                takes = sr.plan(sr.offer(conn, s[1]["haba"], s[1]["take"]), s[2])
                r = ws.create_orders(conn, [s[1]], terminal="PC1", after=lambda c, rows, made: sr.write_reserve(
                    c, order_key=rows[0]["発注キー"], lot_no=rows[0]["LotNo"], width=rows[0]["幅"], length=rows[0]["丈"], takes=takes, terminal="PC1"))
                got = [r.ok, r.message, r.mgr_nos, wait()]
            elif k == "consume":
                with conn:
                    got = [sr.consumed_note(sr.consume(conn, width=s[1], length=s[2], position=s[3], qty=s[4], terminal="PC1")), wait()]
            elif k == "waiting":
                got = [wait(), sr.waiting_by_position(conn)]
            elif k == "confirm":
                got = act(ws.confirm_order(conn, s[1]))
            elif k == "cancel":
                got = act(ws.cancel_order(conn, s[1], terminal=s[2]))
            elif k == "unconfirm":
                got = act(ws.unconfirm_order(conn, s[1], terminal=s[2]))
            elif k == "already":
                got = ws.already_sent(conn, s[1])
            elif k == "list":                     # 日の絞り込みは「今日」で変わるので、全部と今日以外だけ
                got = [dict(r) for r in ws.list_orders(conn, keyword=s[1], include_cancelled=s[3])]
            elif k == "view":
                ws.this_terminal = lambda s=s: s[4]
                d = pw.to_dict(pw.build(conn, mode="material" if s[5] else "field", keyword=s[1], date_filter=s[2], include_cancelled=s[3]))
                sent = ws.already_sent(conn, "L1")
                got = [{k: v for k, v in d.items() if k not in static}, pw.same_lot_note("L1", sent)]
            elif k == "again":                    # 番号が振り直されたあとも同じ発注を指すか
                before = ws.identity(conn, s[1])
                with conn:
                    conn.execute(f"UPDATE {ws.TABLE} SET 管理番号 = 管理番号 + 1000 WHERE 管理番号 = ?", (s[1],))
                got = ws.find_again(conn, s[1], before)
                with conn:
                    conn.execute(f"UPDATE {ws.TABLE} SET 管理番号 = 管理番号 - 1000 WHERE 管理番号 = ?", (s[1] + 1000,))
            elif k == "cut_send":
                rep = printing.Report(title=s[1]["title"], sheets=list(s[1]["sheets"]), setup=printing.PageSetup(margin_mm=s[1]["margin_mm"], extra_css=s[1]["extra_css"]))
                r = cr.send(conn, rep, lot_no=s[2], summary=s[3], terminal=s[4], replace=s[5], again=s[6])
                if r.ok:
                    cuts.append(r.request_id)
                got = [r.ok, r.message, r.reason, r.request_id]
            elif k == "cut_mark":
                rid = cuts[s[1]] if s[1] < len(cuts) else "無い"
                r = cr.mark(conn, rid, s[2], terminal=s[3], side=s[4])
                got = [r.ok, r.message, r.reason, r.request_id]
            elif k == "sync":
                if s[1] < len(cuts):
                    with conn:
                        conn.execute(f"INSERT INTO {cr.EVENT_TABLE} (依頼ID, 状態, 端末, 側, 日時) VALUES (?, ?, ?, '現場', ?)", (cuts[s[1]], s[2], s[3], now))
                got = None
            elif k == "cut_list":
                un = cr.unsent_ids(conn)
                conv = lambda rs: [cr.to_dict(r, terminal=s[2], material=s[3], unsent=un) for r in rs]   # noqa: E731
                got = [conv(cr.recent(conn, limit=10)), conv(cr.open_for_lot(conn, s[1])), cr.unread_count(conn)]
            elif k == "cut_report":
                rid = (cuts[s[1]] if cuts else "") if s[1] >= 0 else "無い"
                r = cr.report_of(conn, rid)
                got = None if r is None else [r.title, r.sheets, r.setup.paper, r.setup.orientation, r.setup.margin_mm, r.setup.extra_css]
            elif k == "raw":
                conn.execute('INSERT INTO "資材パレット注文管理" (登録日時, LotNo, 品名, 発注コード, 単位, 厚, 幅, 丈, 発注数, 確認済み) VALUES (?, \'R\', ?, \'C\', \'台\', 1, 1, 1, ?, ?)', s[1:])
                conn.commit()
                got = None
            else:
                a, b = oe.parse_day(s[2]), oe.parse_day(s[3])
                if a is None or b is None:
                    got = None
                else:
                    r = oe.export(conn, s[1], a, b, base)
                    got = [r.ok, r.message.replace(str(base), "<D>"), r.path.read_bytes().decode("utf-8") if r.path else None]
            # 変わった表だけ記録する
            change = {}
            for t in WH_TABLES:
                rows = [list(r) for r in conn.execute(f'SELECT * FROM "{t}" ORDER BY rowid')]
                before = last.get(t, [])
                if rows != before:
                    change[t] = [len(rows), [[n, r] for n, r in enumerate(rows) if n >= len(before) or r != before[n]]]
                    last[t] = rows
            out.append({"step": s, "now": now, "got": got, "change": change})
    finally:
        uuid.uuid4, db.now_db_string, oe.datetime = real
        ws.this_terminal = real_terminal
    return {"steps": out}


def warehouse_view_data() -> dict:
    """倉庫連携の一覧の見せ方(列・詳しい欄・訊く文)。Python の定数から作る。"""
    from packaging_tool.presenters import warehouse as p
    d = p.to_dict(p.WarehouseViewModel())
    return {"static": {k: d[k] for k in ("columns", "detail_fields", "copy_column", "ask_fields", "ask", "ex_blank_keys")},
            "order_columns": [c for c, _n, _w in p.ORDER_COLUMNS]}


def import_specs_data() -> dict:
    """取り込みの決まり(列・変換・鍵・無くてよい表と列)。Python の定義から作る。

    変換は名前にする(`int0` は「読めなければ 0」など)。名前の付け間違いが無いように、見分けの値を流して同じ答えの
    ものを1つに決める(決められなければ止まる)。
    """
    from packaging_tool import config, db, import_specs as s, sync_import as si
    samples = [None, "", " a ", "12", "2.5", "x", "0", "1", "無効", "no", 3, 2.5, "9e999", b"\x83\x65", "2026/1/2", "2026/01/02 03:04:05", -1, 0]
    cands = {"int": s.to_int, "int0": lambda v: s.to_int(v) or 0, "real": s.to_real, "real0": lambda v: s.to_real(v) or 0.0, "number": s.to_number,
             "number0": lambda v: s.to_number(v) or 0, "text": s.to_text, "general": lambda v: s.to_text(v) or "一般", "flag": s.to_flag,
             "datetime": s.to_datetime_text, "datetime_blank": lambda v: s.to_datetime_text(v) or "", "datetime_now": lambda v: s.to_datetime_text(v) or db.now_db_string()}
    real = db.now_db_string
    db.now_db_string = lambda: "<いま>"
    sign = lambda f: repr([(type(x).__name__, x) for x in map(f, samples)])   # noqa: E731
    try:
        names = {sign(f): n for n, f in cands.items()}
        assert len(names) == len(cands), "見分けられない変換がある"
        conv = lambda spec: [[col, src, names[sign(c)], enc(s.NULL_FALLBACKS.get(c))] for col, src, c in spec]   # noqa: E731
        return {"tables": {t: conv(v) for t, v in s.IMPORT_SPECS.items()}, "lots": {t: conv(v) for t, v in s.LOT_IMPORT_SPECS.items()},
                "lot_source": s.LOT_SOURCE_TABLE, "required": {k: list(v) for k, v in s.REQUIRED_KEY_COLUMNS.items()},
                "blank": {k: list(v) for k, v in s.BLANK_IS_MISSING.items()}, "optional": sorted(s.OPTIONAL_TABLES),
                "optional_columns": {k: sorted(v) for k, v in s.OPTIONAL_COLUMNS.items()}, "merge_keys": si.LOT_MERGE_KEYS,
                "kanban": sorted(s.KANBAN_TABLES), "threshold": list(s.THRESHOLD_TABLES), "lot_files": dict(config.LOT_DB_FILES)}
    finally:
        db.now_db_string = real


def master_admin_data() -> dict:
    """マスタ管理の決まり(どの表を直せるか・列の案内・断りの文)。Python の定数から作る。"""
    from packaging_tool import master_admin as ma, master_browse as mb, master_columns as mc, master_common as m, master_schema as ms, pallet_limit_rules
    example = pallet_limit_rules.SEED[0]["取引先名称"]        # 案内の例の取引先名。公開の場所を増やさないため、Rust は手元DB の初期値から入れる
    sets = lambda d: {k: sorted(v) for k, v in d.items()}   # noqa: E731
    return {
        "managed": [[x.table, x.mark, x.note, x.group] for x in m.MANAGED],
        "view_only": m.VIEW_ONLY_WHY, "view_only_default": m.DEFAULT_VIEW_ONLY,
        "fit_page_why": m.FIT_PAGE_WHY, "fit_locked": sorted(m.FIT_LOCKED_TABLES), "fit_only": sets(m.FIT_ONLY_COLUMNS), "fit_only_why": m.FIT_ONLY_WHY,
        "fit_locked_on_edit": sets(m.FIT_LOCKED_ON_EDIT), "fit_computed": sets(m.FIT_COMPUTED), "fit_column_note": m.FIT_COLUMN_NOTE, "fit_computed_note": m.FIT_COMPUTED_NOTE,
        "stamp": sorted(m.STAMP_COLUMNS), "blank_text": {k: list(v) for k, v in mc.BLANK_TEXT.items()}, "empty_text": sorted(mc.EMPTY_TEXT_TABLES),
        "column_note": [[t, c, n.replace(example, "{取引先の例}")] for (t, c), n in {**mc.COLUMN_NOTE, **mc.BLANK_TEXT_NOTE}.items()],
        "kind_label": mc.KIND_LABEL, "keep_last_row": ma.KEEP_LAST_ROW, "stale_row": ma.STALE_ROW,
        "creatable": sorted(ms.creatable_tables()), "create_why": {t: ms._create_why(t) for t in sorted(ms.creatable_tables())}, "tool_tables": sorted(ms.tool_tables()),
        "auto_create": list(ms.AUTO_CREATE_TABLES), "brought": m.BROUGHT_REGISTRY, "added": m.ADDED_REGISTRY, "registries": list(m.REGISTRIES),
        "row_key": m.ROW_KEY, "row_limit": m.ROW_LIMIT, "dupes_table": mb.DUPES_TABLE,
    }


def floor_plan_data() -> dict:
    return json.loads((ROOT / "packaging_tool" / "floor_plan_default.json").read_text(encoding="utf-8"))


def pallet_map_data() -> dict:
    return json.loads((ROOT / "packaging_tool" / "pallet_map_default.json").read_text(encoding="utf-8"))


def print_parts_data() -> dict:
    """帳票の決まった文(体裁・画面の動き)。Rust の側はこれに中身を差し込む。"""
    from packaging_tool import printing as p, reports as r
    setup = {o: p.PageSetup(orientation=o) for o in (p.LANDSCAPE, p.PORTRAIT)}
    return {"label_script": r.LABEL_FIT_SCRIPT, "label_css": r.LABEL_CSS, "cut_css": r.CUT_CSS + p.PageSetup(orientation=p.PORTRAIT, margin_mm=10.0).bottom_align_css(), "base_css": p.BASE_CSS,
            "note": p._PRINT_NOTE, "bar": p.print_bar("@@NOTE@@"), "bar_send": p.print_bar("@@NOTE@@", send_url="@@URL@@"), "edit_css": p._EDIT_CSS, "edit_hint": p._EDIT_HINT,
            "edit_script": p._EDIT_SCRIPT % {"url": "@@URL@@"}, "pages": {o: [s.to_css(), s.screen_css()] for o, s in setup.items()},
            "cut_pages": (lambda s: [s.to_css(), s.screen_css()])(p.PageSetup(orientation=p.PORTRAIT, margin_mm=10.0))}


def catalog_data() -> dict:
    """部品の見本(`/__catalog`)に出す、コントラストの検査の結果と配置図の見本"""
    from app.routes import catalog
    return {"contrast": catalog._contrast_summary(), "sample_plan": catalog._sample_plan()}


def boot_screen_data() -> dict:
    """起動待機の画面。値の入る所は `@@…@@`(と、待つ間隔の 987654321)"""
    from packaging_tool import boot_screen
    page = boot_screen.render(display_name="@@NAME@@", version_label="@@VERSION@@", token="@@TOKEN@@", app_id="@@APP@@", poll_ms=987654321, home_url="@@HOME@@")
    css = boot_screen.tokens_css()
    assert page.count(css) == 1
    return {"page": page.replace(css, "@@CSS@@"), "fallback": boot_screen._FALLBACK}


def routes_data() -> dict:
    """道と、受ける方法(使えない方法で呼ばれたときに 405 を返すため)。`<…>` は1区切り、`<path:…>` は残り全部"""
    from app import create_app
    out: dict = {}
    for r in create_app("field", token="t", port=1).url_map.iter_rules():
        out.setdefault(re.sub(r"<(?!int:|path:)[^>]+>", "<>", str(r)), set()).update(r.methods)
    return {k: sorted(v) for k, v in sorted(out.items())}


def places_data() -> dict:
    """取り込み元の名前と、初めの管理者パスワード(値は書かず、確かめられる形だけ)。置き場所の既定は config/places.json"""
    import base64
    from packaging_tool import admin_password, config, version_notice
    assert not [k for k in os.environ if k.startswith("PACKAGING_TOOL_") and k.endswith(("_DIR", "_DB", "PASSWORD")) and k not in ("PACKAGING_TOOL_LOCAL_DIR", "PACKAGING_TOOL_LOG_DIR")], "環境変数を外してください"
    salt = b"packaging-tool-1"
    digest = hashlib.pbkdf2_hmac("sha256", config.ADMIN_PASSWORD.encode("utf-8"), salt, admin_password.ITERATIONS)
    hashed = "$".join(["pbkdf2", str(admin_password.ITERATIONS), base64.b64encode(salt).decode(), base64.b64encode(digest).decode()])
    return {"material_db": config.MATERIAL_DB_NAME, "kanban_db": config.KANBAN_DB_NAME, "threshold_db": config.THRESHOLD_DB_NAME,
            "admin": hashed, "notice_mark": version_notice.MARK, "notice": version_notice.TEXT}


DATA_FILES = {"places.json": places_data, "routes.json": routes_data, "catalog.json": catalog_data, "boot_screen.json": boot_screen_data, "print_parts.json": print_parts_data, "local_schema.json": local_schema_data, "import_specs.json": import_specs_data, "warehouse_view.json": warehouse_view_data,
              "master_admin.json": master_admin_data, "floor_plan_default.json": floor_plan_data, "pallet_map_default.json": pallet_map_data}

# 業2 取り込み(表の総入れ替え・仕掛台帳・実績)
def import_files(rnd) -> dict:
    """取り込み元のファイル(表 → 列と行)。値には、空・文字化け・数でないもの・小数を混ぜる。"""
    from packaging_tool import import_specs as s, pattern_store as ps
    pool = [None, "", "  ", "12", "2.5", "x", 7, 3.5, "1,000", "ｱﾙﾐ", "①".encode("cp932"), "テスト".encode("cp932"), "9e999", "0", "1", "2026/1/5", "2026/01/05 7:08:09", "-3", 1e6, "無効"]

    def table(cols, n, drop=()):
        cols = [c for c in cols if c not in drop]
        return {"cols": cols, "rows": [[enc(rnd.choice(pool)) for _ in cols] for _ in range(n)]}
    master = {}
    for name, spec in s.IMPORT_SPECS.items():
        if name in s.KANBAN_TABLES or name in s.THRESHOLD_TABLES:
            continue
        srcs = [src for _c, src, _v in spec] + ["余計な列"]
        master[name] = table(srcs, rnd.choice([0, 1, 6, 9]))
    master["PalletMaster"] = table([src for _c, src, _v in s.IMPORT_SPECS["PalletMaster"]], 14)
    master["アクセス権限"] = table(["ログインID", "PC名", "権限", "有効", "備考"], 12)
    master["資材パレット注文管理"] = table([src for _c, src, _v in s.IMPORT_SPECS["資材パレット注文管理"]], 5, ("送信端末", "発注キー"))
    master["梱包保護材"] = table([src for _c, src, _v in s.IMPORT_SPECS["梱包保護材"]], 5, ("板幅", "備考"))
    del master["BoardMaster"], master["予定ロット"]
    key_lost = {"PalletMaster": table([src for _c, src, _v in s.IMPORT_SPECS["PalletMaster"]], 3, ("幅",))}

    def lots(name, ids, n, drop=(), more=()):
        spec = s.LOT_IMPORT_SPECS[name]
        got = table([src for _c, src, _v in spec] + list(more), n, drop)
        key = next(src for c, src, _v in spec if c == {"仕掛ロット": "ロット番号", "仕掛引当": "ロット番号", "仕掛受注": "受注番号"}[name])
        for r in got["rows"]:
            r[got["cols"].index(key)] = rnd.choice(ids)
            for c in ("BOX設計_板厚", "BOX設計_板幅", "BOX設計_板丈", "BOX最終実績_板厚", "BOX最終実績_板幅", "製造板丈"):
                if c in got["cols"]:
                    r[got["cols"].index(c)] = enc(rnd.choice([0, 0, 1.5, "900", None]))
            if "BOX最終実績_設備名" in got["cols"]:
                r[got["cols"].index("BOX最終実績_設備名")] = rnd.choice(["BOX", "hot ", "", None])
        return {"仕掛": got}
    a, b = ["L1", "L2", "L3", None, ""], ["L2", "L3", "L8", "L9", " ", None]
    design = ("BOX設計_設備名", "BOX番号", "BOX設計_板厚", "BOX設計_板幅", "BOX設計_板丈")
    course = ("設計_設備ｺｰｽ", "実績_設備ｺｰｽ", "VC")
    head = ["実績ID", *[n for n, _k in ps.HEADER_COLUMNS]]

    def patterns(ids, change=()):
        out = {"パレット実績ヘッダ": {"cols": head, "rows": []}}
        for t, cols, _o in ps.DETAIL_TABLES:
            out[t] = {"cols": ["実績ID", *[n for n, _k in cols]], "rows": []}
        for i in ids:
            out["パレット実績ヘッダ"]["rows"].append([str(i), 2, "1100", 1100, 900, 800, 0, "", "A", None, 0, "", "", "", f"L{i}", "", f"2026/12/0{i % 9 + 1}", "x", str(i + (100 if (i, "回数") in change else 0)), f"s{i}"])
            if (i, "中身") in change:
                out["パレット実績ヘッダ"]["rows"][-1][7] = "B"
            for t, cols, _o in ps.DETAIL_TABLES:
                for n in range(i % 3 + 1):
                    out[t]["rows"].append([i, *[("上" if k == "TEXT" else n) for _c, k in cols]])
        return out
    return {"マスタ": master, "鍵が無い": key_lost, "看板": {n: table([src for _c, src, _v in s.IMPORT_SPECS[n]], 4) for n in sorted(s.KANBAN_TABLES)[:3]},
            "ロット1": lots("仕掛ロット", a, 12), "ロット2": lots("仕掛ロット", b, 12, course, design), "ロット1古い": lots("仕掛ロット", a, 4, course), "ロット0行": lots("仕掛ロット", a, 0),
            "引当1": lots("仕掛引当", a, 5), "引当2": lots("仕掛引当", b, 9), "受注1": lots("仕掛受注", a, 5), "受注2": lots("仕掛受注", b, 9),
            "実績1": patterns([1, 2, 3, 4, 5]), "実績2": patterns([2, 3, 4, 7], {(3, "回数"), (4, "中身")}), "実績なし": {"ほか": {"cols": ["a"], "rows": []}},
            "実績多い": patterns([2, 3, 4, *range(10, 30)]), "壊れた": None}


IMPORT_STEPS = [
    ("tables", "マスタ", "*"), ("tables", "鍵が無い", ["PalletMaster"]), ("tables", "看板", "kanban"), ("tables", "壊れた", ["PalletMaster", "プロテック条件"]),
    ("sql", "INSERT INTO 発注コメント (発注キー, コメントID, 本文) VALUES ('K', 'new', '未送信')"), ("tables", "マスタ", ["発注コメント", "発注コメント閲覧", "CornerboardMaster"]),
    ("sql", "UPDATE 発注コメント SET 作成元 = '取込'"), ("sql", "UPDATE 資材パレット注文管理 SET 印未反映 = '1' WHERE 管理番号 = (SELECT MIN(管理番号) FROM 資材パレット注文管理)"), ("tables", "マスタ", ["資材パレット注文管理", "発注コメント"]),
    ("sql", "UPDATE 資材パレット注文管理 SET 印未反映 = ''"), ("sql", "CREATE TRIGGER 邪魔 BEFORE INSERT ON 松板角材 BEGIN SELECT RAISE(ABORT, '書けません'); END"), ("tables", "マスタ", ["松板角材", "資材パレット注文管理"]),
    ("lot", "仕掛ロット", "ロット1", None, 0), ("lot", "仕掛ロット", "ロット1", "ロット2", 0), ("lot", "仕掛ロット", "ロット1", "ロット1", 0), ("lot", "仕掛ロット", "ロット1古い", "ロット2", 0),
    ("lot", "仕掛ロット", "ロット0行", "ロット2", 0), ("lot", "仕掛ロット", "壊れた", "ロット2", 90), ("lot", "仕掛ロット", "壊れた", "ロット2", 200), ("lot", "仕掛ロット", "壊れた", "ロット2", 210), ("lot", "仕掛ロット", "壊れた", None, 400),
    ("lot", "仕掛引当", "引当1", "引当2", 0), ("lot", "仕掛受注", "受注1", "受注2", 0), ("lot", "仕掛受注", "受注1", "壊れた", 0),
    ("patterns", "実績1"), ("patterns", "実績1"), ("patterns", "実績2"), ("patterns", "実績多い"), ("patterns", "壊れた"), ("patterns", "実績なし"), ("patterns", "実績1"),
]


def golden_import(many: int) -> dict:
    import random
    import sqlite3
    from datetime import datetime as real_dt, timedelta

    from packaging_tool import db, import_diag, import_specs as s, lot_first_failures as lf, pattern_store, pattern_sync, source_db, sync_import as si

    rnd = random.Random(2)
    files = import_files(rnd)
    base = Path(tempfile.mkdtemp(prefix="pt-imp-"))
    dec = lambda v: float(v["f"]) if isinstance(v, dict) and "f" in v else bytes.fromhex(v["b"]) if isinstance(v, dict) else v   # noqa: E731
    for name, tables in files.items():
        path = base / f"{name}.sqlite3"
        if tables is None:
            path.write_bytes(b"SQLite format 3\0" + b"x" * 200)
            continue
        c = sqlite3.connect(str(path))
        for t, d in tables.items():
            cols = ", ".join(source_db.quote_identifier(x) for x in d["cols"])
            c.execute(f"CREATE TABLE {source_db.quote_identifier(t)} ({cols})")
            c.executemany(f"INSERT INTO {source_db.quote_identifier(t)} VALUES ({', '.join('?' * len(d['cols']))})", [[dec(v) for v in r] for r in d["rows"]])
        c.commit()
        c.close()
    conn = sqlite3.connect(str(base / "手元.db"))
    conn.row_factory = sqlite3.Row
    db.apply_schema(conn)
    lines, notes = [], []
    real = import_diag.write, db.now_db_string, lf.datetime
    import_diag.write = lines.append
    names = [*s.IMPORT_SPECS, *s.LOT_IMPORT_SPECS, si.BOX_CHOICE_TABLE, si.COURSE_UNKNOWN_TABLE, "パレット実績ヘッダ", *[t for t, _c, _o in pattern_store.DETAIL_TABLES], "つながっている共有"]
    last, out = {}, []
    mask = lambda v: json.loads(json.dumps(v, ensure_ascii=False).replace(str(base), "<D>"))   # noqa: E731
    try:
        for step in IMPORT_STEPS:
            lines.clear(), notes.clear()
            clock = real_dt(2026, 12, 30, 8, 0, 0) + timedelta(seconds=step[4] if step[0] == "lot" else 0)
            now = clock.strftime("%Y-%m-%d %H:%M:%S")
            db.now_db_string = lambda now=now: now

            class Fixed(real_dt):
                @classmethod
                def now(cls, tz=None):
                    return clock
            lf.datetime = Fixed
            note = lambda pct, msg, ok=True: notes.append([pct, msg, ok])   # noqa: E731
            got = si.ImportResult()
            if step[0] == "sql":
                conn.execute(step[1])
                conn.commit()
                got = None
            elif step[0] == "tables":
                want = {"*": [t for t in s.IMPORT_SPECS if t not in s.KANBAN_TABLES and t not in s.THRESHOLD_TABLES], "kanban": [t for t in s.IMPORT_SPECS if t in s.KANBAN_TABLES]}.get(step[2] if isinstance(step[2], str) else "", step[2])
                # 前の版と同じく、別のファイルへの付け替えを止めない(送る物の有無は表ごとに見る)
                conn.execute("DROP TABLE IF EXISTS つながっている共有")
                conn.commit()
                got = si.import_tables(conn, base / f"{step[1]}.sqlite3", {t: s.IMPORT_SPECS[t] for t in want}, required=s.REQUIRED_KEY_COLUMNS, blank_is_missing=s.BLANK_IS_MISSING,
                                       optional=s.OPTIONAL_TABLES, fallbacks=s.NULL_FALLBACKS, progress=note, progress_range=(5, 50))
                step = (*step[:2], want)
            elif step[0] == "lot":
                si.import_lot_table(conn, step[1], base / f"{step[2]}.sqlite3", base / f"{step[3]}.sqlite3" if step[3] else None, result=got, progress=note, progress_range=(50, 100))
            else:
                got = {k: v for k, v in vars(pattern_sync._import_from(conn, base / f"{step[1]}.sqlite3")).items()}
            if isinstance(got, si.ImportResult):
                got = {"imported": [list(x) for x in got.imported.items()], "skipped": [list(x) for x in got.skipped.items()], "errors": got.errors, "notes": got.notes,
                       "warnings": got.warnings, "missing_optional": got.missing_optional, "unreadable": got.unreadable}
            change = {}
            for t in names:
                try:
                    cols = [r[1] for r in conn.execute(f'PRAGMA table_info("{t}")') if r[1] not in ("明細ID", "覚えた日時")]
                    rows = [[enc(v) for v in r] for r in conn.execute(f'SELECT {", ".join(source_db.quote_identifier(c) for c in cols)} FROM "{t}" ORDER BY rowid')] if cols else []
                except sqlite3.Error:
                    rows = []
                if t == si.COURSE_UNKNOWN_TABLE:
                    rows.sort()                    # Python は集合から足すので、並びは起動のたびに変わる
                if rows != last.get(t, []):
                    change[t] = mask(rows)
                last[t] = rows
            out.append(mask({"step": list(step), "now": now, "got": got, "diag": list(lines), "progress": list(notes), "change": change}))
    finally:
        import_diag.write, db.now_db_string, lf.datetime = real
        conn.close()
    return {"files": files, "steps": out}


# 業3 予定ロット・業11 日報との突き合わせ(でたらめな操作の列)
def golden_lot_plans(many: int) -> dict:
    import random
    import sqlite3
    from datetime import datetime as real_dt, timedelta

    from packaging_tool import db, lot_plans as lp, nippou_done as nd, outbox_sync, sync_writeback

    rnd = random.Random(3)
    base = Path(tempfile.mkdtemp(prefix="pt-plan-"))
    conn = sqlite3.connect(str(base / "手元.db"))
    conn.row_factory = sqlite3.Row
    db.apply_schema(conn)
    spec = next(s for s in sync_writeback.WRITEBACK_SPECS if s.sqlite_table == lp.TABLE)
    outbox_sync.ensure_sync_table(conn)
    ids = iter(f"p{i:031x}" for i in range(99999))

    class U:
        def __init__(self):
            self.hex = next(ids)
    real = lp.uuid.uuid4, lp.now_db_string
    lp.uuid.uuid4 = U
    lots = ["1P0101", "1p0102", "１Ｐ０１０３", " 1P0104 ", "TST0001", "", "1P0105"]
    lines = ["L-1", "ＨＶＣ", "HVC", " LVC", "機側", "", "L1"]
    shared_cols = ["管理番号", "予定ID", "LotNo", "ライン", "状態", "送った端末", "送った人", "送った日時", "要約"]
    clock = real_dt(2026, 12, 1, 6, 0, 0)
    steps, last = [], None

    def rows_of():
        return {t: [[enc(v) for v in r] for r in conn.execute(f'SELECT * FROM "{t}" ORDER BY rowid')] for t in (lp.TABLE, lp.SEEN_TABLE)} | {
            "送り": [[r[0], r[1], r[2]] for r in conn.execute("SELECT テーブル名, 行ID, 状態 FROM Access同期記録 ORDER BY CAST(行ID AS INTEGER)")]}
    try:
        for i in range(many or 320):
            clock += timedelta(seconds=rnd.choice([1, 50, 4000, 40000]))
            now = clock.strftime("%Y-%m-%d %H:%M:%S")
            lp.now_db_string = lambda now=now: now
            known = [r[0] for r in conn.execute("SELECT 予定ID FROM 予定ロット")] + ["無い", ""]
            what = rnd.choice(["send"] * 5 + ["cancel", "finish", "finish", "auto", "seen", "seen", "list", "merge", "nippou", "sent", "odd"])
            a: dict = {}
            term, who = rnd.choice(["PC1", "ＰＣ２", ""]), rnd.choice(["", "1001"])
            if what == "send":
                a = {"lot_no": rnd.choice(lots), "line": rnd.choice(lines), "summary": rnd.choice(["", "A / B"]), "terminal": term, "sender": who}
                got = vars(lp.send(conn, a["lot_no"], a["line"], terminal=term, sender=who, summary=a["summary"]))
            elif what == "cancel":
                a = {"lot_no": rnd.choice(lots), "terminal": term, "sender": who}
                got = vars(lp.cancel(conn, a["lot_no"], terminal=term, sender=who))
            elif what == "finish":
                a = {"plan_id": rnd.choice(known[-12:]), "lines": rnd.sample(lines, 2), "leader": rnd.random() < .4, "terminal": term, "sender": who}
                got = vars(lp.finish(conn, a["plan_id"], lines=a["lines"], leader=a["leader"], terminal=term, sender=who))
            elif what == "auto":
                a = {"plan_id": rnd.choice(known[-8:]), "note": rnd.choice(["", "日報: x"]), "terminal": term, "sender": nd.SENDER}
                got = vars(lp.finish_auto(conn, a["plan_id"], terminal=term, sender=nd.SENDER, note=a["note"]))
            elif what == "seen":
                a = {"plan_id": rnd.choice(known[-12:]), "opened": rnd.random() < .5}
                got = {"ok": lp.mark_seen(conn, a["plan_id"], opened=a["opened"])}
            elif what == "list":
                a = {"lines": rnd.sample(lines, 3), "lot": rnd.choice(lots)}
                one = lambda p: p.to_dict() if p else None   # noqa: E731
                got = {"list": [p.to_dict() for p in lp.for_lines(conn, a["lines"], now=clock)], "current": one(lp.current(conn, a["lot"])), "done": one(lp.last_done(conn, a["lot"]))}
            elif what == "odd":                          # 確認の記録・日時の空など、手で入った変わった行
                a = {"sql": rnd.choice([f"INSERT INTO 予定ロット (予定ID, LotNo, ライン, 状態, 送った日時, 共有番号) VALUES ('odd{i}', '1P0101', 'HVC', '予定', '{now}', {i})",
                                        f"INSERT INTO 予定ロット (予定ID, LotNo, ライン, 状態, 送った日時) VALUES ('odd{i}', '1P0109', 'L-1', '作業済み', '')",
                                        f"INSERT INTO 予定ロット確認 (予定ID, 確認日時, 開いた) VALUES ('odd{i}', '', 1)"])}
                conn.execute(a["sql"])
                conn.commit()
                got = None
            elif what == "sent":                         # 送り終えた(共有に入った)
                n = outbox_sync.pending_rows(conn, spec)
                take = [r["管理番号"] for r in n[:rnd.randint(0, 3)]]
                a = {"ids": take}
                outbox_sync.mark_synced(conn, spec, take)
                got = None
            elif what == "merge":
                mine = [dict(r) for r in conn.execute("SELECT * FROM 予定ロット ORDER BY 管理番号")]
                kind = rnd.choice(["rows"] * 6 + ["none", "broken"])
                share = [[enc(v) for v in (1000 + i * 10 + k, r["予定ID"], r["LotNo"], r["ライン"], r["状態"], r["送った端末"], r["送った人"], r["送った日時"], r["要約"])]
                         for k, r in enumerate(mine) if rnd.random() < .6][:9]
                share.append([rnd.choice([None, "12", 7]), rnd.choice([f"他{i}", "", None]), "1P0102", "ＨＶＣ", lp.PLANNED, None, "", now, None])
                a = {"kind": kind, "rows": share, "file": f"共有{len(steps)}.sqlite3"}
                path = base / a["file"]
                if kind == "broken":
                    path.write_bytes(b"SQLite format 3\0" + b"x" * 99)
                else:
                    c = sqlite3.connect(str(path))
                    c.execute(f"CREATE TABLE {lp.TABLE if kind == 'rows' else 'ほか'} ({', '.join(shared_cols)})")
                    if kind == "rows":
                        c.executemany(f"INSERT INTO {lp.TABLE} VALUES ({', '.join('?' * len(shared_cols))})", share)
                    c.commit()
                    c.close()
                conn.execute("DROP TABLE IF EXISTS つながっている共有")
                conn.commit()
                got = {"done": lp._merge_keeping_unsent(conn, path, (i, 1)), "stamped": lp._seen_stamp.get(str(path)) == (i, 1)}
            else:
                plan_lines = ["HVC", "ＨＶＣ", "LVC", "L-1"]
                rows = [[(clock - timedelta(days=rnd.choice([0, 0, 1, 3]))).strftime(rnd.choice(["%Y/%m/%d", "%Y-%m-%d 00:00:00"])), rnd.choice([1, 2]), rnd.choice([1, 2]), k,
                         rnd.choice(lots), rnd.choice(["", "8"]), "", "", "", rnd.choice(["", "3"])] for k in range(rnd.randint(0, 9))]
                a = {"lines": plan_lines, "rows": rows, "file": f"日報{len(steps)}.sqlite3", "terminal": term}
                c = sqlite3.connect(str(base / a["file"]))
                for ln in ("HVC", "LVC"):
                    c.execute(f'CREATE TABLE "T_日報明細_{ln}" (報告日, 直, 頁, 行番号, LOT, KZ, KH, SZ, SH, MAI)')
                    c.executemany(f'INSERT INTO "T_日報明細_{ln}" VALUES (?,?,?,?,?,?,?,?,?,?)', rows)
                c.commit()
                c.close()
                try:
                    got = nd.check(conn, lines=plan_lines, path=base / a["file"], terminal=term, now=clock).to_dict()
                    got["path"] = a["file"]
                except ValueError as exc:
                    got = {"error": str(exc)}
            now_rows = rows_of()
            steps.append({"what": what, "now": now, "args": a, "got": got, "db": now_rows if now_rows != last else None})
            last = now_rows
    finally:
        lp.uuid.uuid4, lp.now_db_string = real
        lp.forget_seen_stamp()
        conn.close()
    return {"shared_cols": shared_cols, "steps": steps}


def golden_fit_ranges(many: int) -> dict:
    """業6 適合範囲の計算し直し(決まりの順・書き方のゆれ・帯の穴・帯の外・補い)。"""
    import random
    import sqlite3

    from packaging_tool import db, pallet_service as ps, pallet_symbol, pallet_threshold as pt

    rnd = random.Random(6)
    syms = ["", "C1", "ｃ１", "C1 ﾊﾟﾚｯﾄ台", "強度UP", "強度ｕｐ ﾊﾟﾚｯﾄ台 薄板用5x10", "EXﾀｲﾄ", "P7", " P 7 ", "パレット蓋", "５×１０", "5*10", "x5", "A8 ﾊﾟﾚｯﾄ蓋 標準"]
    inds = ["", "一般", "5x10", "５ｘ１０", "5 × 10", "5✕10", "4X8", "4＊8", "EX2方向", "1×2", "自動車"]
    sizes = [0, 1, 150, 151, 305, 1030, 1490, 2970, 1550.7, "1219", " 2438 ", "abc", -5, 999999, 1000000, 7200]
    sets = []
    for i in range(70):
        conn = sqlite3.connect(":memory:")
        conn.row_factory = sqlite3.Row
        db.apply_schema(conn)
        sql = []
        if i % 3 == 1:                               # 固定の表を足す・外す・直す
            sql += rnd.sample(["UPDATE PalletSymbolMaster SET 有効 = 0 WHERE 記号 IN ('C1', 'P7')",
                                "INSERT INTO PalletSymbolMaster (記号, 巾適合最小値, 巾適合最大値, 丈適合最小値, 丈適合最大値, 桁数, 脚数, 有効, 並び順, 備考) VALUES ('5x10', 1, 2, 3, 4, 0, 9, 1, 5, '')",
                                "INSERT INTO PalletIndustryMaster (業界, 巾適合最小値, 巾適合最大値, 丈適合最小値, 丈適合最大値, 有効, 並び順, 備考) VALUES ('自動車', 11, 12.9, 13, 14, 1, 0, '')",
                                "UPDATE PalletComboMaster SET 記号 = '', 業界 = '一般'",
                                "DELETE FROM PalletIndustryMaster"], 2)
        if i % 7 == 3:                               # 帯が繋がっていない・空・逆さ・読めない
            sql.append(rnd.choice(["DELETE FROM PalletHabaThreshold WHERE 入力最小値 = 151", "UPDATE PalletDakeThreshold SET 有効 = 0",
                                   "UPDATE PalletAshiThreshold SET 入力最大値 = 99999 WHERE 入力最大値 = 999999", "UPDATE PalletKetaThreshold SET 入力最大値 = -1 WHERE 入力最小値 = 0",
                                   "DROP TABLE PalletDakeThreshold", "UPDATE PalletAshiThreshold SET 入力最小値 = 1 WHERE 入力最小値 = 0"]))
        for s in sql:
            conn.execute(s)
        rows = [[rnd.choice(sizes), rnd.choice(sizes), rnd.choice(inds), rnd.choice(syms), rnd.choice([0, 0, "", " ", "0.0", 3, "4"]), rnd.choice([0, 0, "", 5, "x"])]
                for _ in range(rnd.randint(0, 24) if i % 10 else 0)]
        kept = []
        for r in rows:
            try:
                conn.execute("INSERT INTO PalletMaster (幅, 丈, 業界, 記号, 脚数, 桁数, 位置, 更新日時) VALUES (?, ?, ?, ?, ?, ?, '', '')", r)
                kept.append([enc(v) for v in r])
            except sqlite3.IntegrityError:
                pass
        conn.commit()
        got = ps.recompute_fit_ranges(conn)
        out = {k: v for k, v in vars(got).items() if k != "loose"} | {"loose": [[m.number, m.column, m.raw, m.matched] for m in got.loose]}
        sets.append({"sql": sql, "rows": kept, "got": out, "db": [[enc(v) for v in r] for r in conn.execute(
            "SELECT 管理番号, 巾適合min, 巾適合max, 丈適合min, 丈適合max, 脚数, 桁数 FROM PalletMaster ORDER BY 管理番号")]})
        conn.close()
    texts = [s for s in syms + inds if s is not None] + ["".join(rnd.choice("5x10 X*＊×✖ｘＸ　\u00a0aZ²①٣ﾊﾟ") for _ in range(rnd.randint(1, 7))) for _ in range(400)]
    return {"sets": sets, "keys": [[s, ps.normalize_key(s), pallet_symbol.base_symbol(s)] for s in texts]}


def share_dump(path) -> dict:
    """共有のファイルの全部の表(作りと、行番号ごとの行)"""
    import sqlite3
    conn = sqlite3.connect(path)
    try:
        return {name: {"ddl": sql, "rows": {str(r[0]): json.dumps([enc(v) for v in r[1:]], ensure_ascii=False) for r in conn.execute(f'SELECT rowid, * FROM "{name}"')}}
                for name, sql in conn.execute("SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")}
    finally:
        conn.close()


def share_changed(now, was) -> dict:
    """変わった行だけ(消えた行・表は None。新しい表・列の変わった表は作りも)"""
    out = {k: None for k in was if k not in now}
    for k, v in now.items():
        old = was.get(k, {"rows": {}})
        rows = {n: r for n, r in v["rows"].items() if old["rows"].get(n) != r} | {n: None for n in old["rows"] if n not in v["rows"]}
        new = k not in was or v.get("ddl") != old.get("ddl")
        if rows or new:
            out[k] = ({"ddl": v["ddl"]} if new and "ddl" in v else {}) | {"rows": rows}
    return out


def golden_fit_setting(many: int) -> dict:
    """業6 パレット適合設定(探す・見本・確かめ・反映・元に戻す)。共有の2つのファイルは試験用に作ったもの。"""
    import random
    import sqlite3
    import tempfile
    from datetime import datetime as real
    from unittest import mock

    from packaging_tool import app_config, config, data_sync, db, fit_setting as fs, import_specs, pallet_service as ps, pallet_threshold as pt, sync_sources
    from tests.test_fit_setting import MASTER_DDL, UNTYPED_MASTER_DDL, make_threshold
    from tests.test_fit_setting import _ddl

    rnd = random.Random(66)
    clock = {"now": real(2026, 10, 1, 8, 0, 0)}

    class Clock(real):
        @classmethod
        def now(cls, tz=None):
            return clock["now"]

    local_tables = ["PalletMaster", *pt.TABLES]

    def dump_local(conn):
        out = {}
        for t in local_tables:
            out[t] = {"rows": {str(r[0]): json.dumps([enc(v) for v in r[1:]], ensure_ascii=False) for r in conn.execute(f"SELECT rowid, * FROM [{t}]")}}
        return out

    places = [(1035, 3150), (1219, 2438), (1000, 2000), (1030, 2100), (1524, 3048), (914, 1829), (1050, 3150), (1035, 2438)]
    inds, syms = ["", "一般", "4×8", "5x10", "自動車", "特注"], ["", "", "", "C1 ﾊﾟﾚｯﾄ台", "強度UP", "Z9", "Z9 ﾊﾟﾚｯﾄ台", "EXﾀｲﾄ"]
    sets, base = [], {}
    with tempfile.TemporaryDirectory() as tmp:
        for i in range(50):
            root = Path(tmp) / f"s{i}"
            root.mkdir()
            untyped = bool(i % 2)
            threshold = make_threshold(root / "t.sqlite3", untyped=untyped)
            master = root / "m.sqlite3"
            conn = sqlite3.connect(master)
            conn.executescript(UNTYPED_MASTER_DDL if untyped else MASTER_DDL)
            for sql in _ddl(import_specs.PALLET_LIMIT_TABLE):
                conn.execute(sql)
            picks = rnd.sample(places, 3)
            for no in range(1, rnd.randint(6, 14)):
                w, l = rnd.choice(picks)
                stock = rnd.random() < 0.25
                row = (no, w, l, rnd.choice(inds[:2] if rnd.random() < 0.5 else inds), rnd.choice(syms), f"A-{no}" if stock else "", rnd.randint(1, 9) if stock else 0,
                       "" if stock else "要", rnd.choice([0, 3]), rnd.choice([0, 4]), "" if stock or rnd.random() < 0.05 else f"P-{no}", rnd.choice(["台", "枚"]))
                conn.execute("INSERT INTO PalletMaster (管理番号, 幅, 丈, 業界, 記号, 位置, 在庫数, リスト管理, 桁数, 脚数, コード, 単位, 備考, 更新日時)"
                             " VALUES (?,?,?,?,?,?,?,?,?,?,?,?,'',?)", (*(tuple(map(str, row)) if untyped else row), rnd.choice(["2026-01-01 00:00:00", "2026/01/01 00:00:00", ""])))
            for k, (w, l) in enumerate(picks[:rnd.randint(0, 2)]):
                conn.execute('INSERT INTO "パレット限定条件" (包装仕様NO, 業界, パレット幅, パレット丈, 更新日時) VALUES (?,?,?,?,?)', (f"1P{k}", rnd.choice(["", "一般", "4×8"]), w, l, "2026/01/01 00:00:00"))
            conn.commit()
            conn.close()
            if i % 7 == 3:                            # 使われなくなった表の行(外してある)・日時の書き方
                conn = sqlite3.connect(threshold)
                conn.execute("INSERT INTO PalletSymbolMaster (ID, 記号, 巾適合最小値, 巾適合最大値, 丈適合最小値, 丈適合最大値, 桁数, 脚数, 有効, 並び順, 備考, 更新日時)"
                             " VALUES (90, 'Z9', 1, 2, 3, 4, 0, 0, 0, 0, '', '')")
                conn.execute("UPDATE PalletHabaThreshold SET 更新日時 = '2026-09-07T15:23:55'")
                conn.commit()
                conn.close()
            local = sqlite3.connect(":memory:")
            local.row_factory = sqlite3.Row
            db.apply_schema(local)

            def follow(conn, t, m):
                try:
                    fs._import(conn, t, import_specs.THRESHOLD_TABLES)
                    fs._import(conn, m or master, fs.MASTER_TABLES)
                    ps.recompute_fit_ranges(conn)
                except Exception:                     # noqa: BLE001
                    pass
                return ""

            there = {"threshold": threshold, "master": master}
            plans, steps = [], []
            allowed = {"why": None}
            with mock.patch.object(fs, "datetime", Clock), mock.patch.object(data_sync, "find_threshold_db", lambda *a, **k: there["threshold"]), \
                    mock.patch.object(data_sync, "find_material_db", lambda *a, **k: there["master"]), mock.patch.object(app_config, "local_dir", lambda name: root / name), \
                    mock.patch.object(fs, "can_edit", lambda conn: (allowed["why"] is None, allowed["why"] or "")), mock.patch.object(fs, "_follow", follow), \
                    mock.patch.object(db, "now_db_string", lambda: "2026-10-01 08:00:00"), mock.patch.object(config, "threshold_db_dir", lambda: "置き場所"), mock.patch.object(sync_sources, "material_db_missing_why", lambda: "梱包資材マスタが見つかりません(置き場所)。"), \
                    mock.patch.object(fs, "_who", lambda: {"pc": "PC-1", "login": "user1"}):
                follow(local, threshold, master)
                was = {"t": share_dump(threshold), "m": share_dump(master), "l": dump_local(local)}
                name = "文字" if untyped else "数"
                old = base.setdefault(name, was)
                first = {"base": name} | {k: share_changed(was[k], old[k]) for k in was}

                def whys():
                    out = []
                    for fn in (fs._threshold_path, fs._master_path):
                        try:
                            fn()
                            out.append("")
                        except fs.FitError as exc:
                            out.append(str(exc))
                    return out

                def step(what, body, **more):
                    nonlocal was
                    clock["now"] = real(2026, 10, 1, 8, len(steps) % 60, i % 60)
                    entry = {"what": what, "now": f"{clock['now']:%Y-%m-%d %H:%M:%S}", "body": enc(body), "why": whys(), "refused": allowed["why"],
                             "gone": [k for k, v in there.items() if v is None], **more}
                    try:
                        if what == "fit_find":
                            got = fs.find(local, body["width"], body["length"])
                        elif what == "fit_plan":
                            plan = (fs.plan_size if body.get("kind") == "size" else fs.plan_fit)(local, body)
                            plans.append(plan)
                            got = plan.to_dict() | {"id": f"g{i}-{len(steps)}"}
                            plan.name = got["id"]
                        elif what == "fit_check":
                            got = fs.check_product(body["real"], body["width"], body["length"])
                        elif what == "fit_apply":
                            got = vars(fs.apply(local, body["real"]))
                        elif what == "fit_undo":
                            got = vars(fs.undo(local, body["log_no"]))
                        elif what == "fit_history":
                            got = {"history": fs.history()}
                        entry["got"] = got
                    except fs.FitError as exc:
                        entry["refused_by"] = [str(exc), exc.reason]
                    entry["body"].pop("real", None)
                    now = {"t": share_dump(threshold), "m": share_dump(master), "l": dump_local(local)}
                    entry |= {k: c for k in now if (c := share_changed(now[k], was[k]))}
                    was = now
                    steps.append(json.loads(json.dumps(enc(entry), ensure_ascii=False).replace(str(root), "{root}")))
                    return entry.get("got")

                def other(file, sql):                 # ほかの端末・しくじりのまね
                    nonlocal was
                    conn = sqlite3.connect(there[file] or root / "none")
                    conn.executescript(sql)
                    conn.commit()
                    conn.close()
                    was = {"t": share_dump(threshold), "m": share_dump(master), "l": was["l"]}
                    steps.append({"what": "sql", "file": file, "sql": sql})

                def a_size():
                    return rnd.choice(picks) if rnd.random() < 0.93 else rnd.choice(places)

                for n in range(14):
                    w, l = a_size()
                    kind = rnd.choice(["find", "fit", "fit", "fit", "size", "size", "undo", "odd"])
                    found = step("fit_find", {"width": rnd.choice([w, str(w), float(w)]), "length": l}) if kind in ("find", "fit", "size") else None
                    groups = [g["key"] for g in (found or {}).get("groups", [])]
                    plan = None
                    if kind == "fit":
                        g = next((g for g in found["groups"]), None) if not groups else rnd.choice(found["groups"])
                        fit = (g or {"fit": dict.fromkeys(fs.SHOWN_COLUMNS, 900)})["fit"]
                        move = rnd.choice([0, 0, 5, -10, 20])
                        move_l = rnd.choice([0, 0, -5, 10, -20]) if move else rnd.choice([-5, -30, 10])
                        body = {"width": w, "length": str(l), "group": g["key"] if g and rnd.random() < 0.85 else "", "w_min": fit["巾適合min"] - abs(move), "w_max": fit["巾適合max"] + move,
                                "l_min": fit["丈適合min"], "l_max": fit["丈適合max"] + move_l}
                        if rnd.random() < 0.7 and g:
                            body["option"] = rnd.choice(["edit"] if g["rule"] not in ("band", ps.RULE_BAND) else ["split", "split", "band", "add_symbol", "add_industry"])
                        if rnd.random() < 0.06:
                            body[rnd.choice(["w_min", "l_max", "l_min"])] = rnd.choice(["", 99999, "abc", None])
                        plan = step("fit_plan", body)
                    elif kind == "size":
                        g = rnd.choice(groups) if groups and rnd.random() < 0.95 else ""
                        nw, nl = rnd.choice([(w + 10, l), (w, l - 5), (w - 20, l + 30), rnd.choice(places)])
                        body = {"kind": "size", "width": w, "length": l, "group": g, "new_width": nw, "new_length": nl}
                        codes = [r["code"] for x in found["groups"] if x["key"] == g for r in x["rows"] if r["kind"] == "catalog"]
                        if rnd.random() < 0.3:
                            body["rows"] = codes[:1]
                        if rnd.random() < 0.35:
                            body["codes"] = {c: f"N{n}-{c}" if rnd.random() < 0.93 else "P-1" for c in codes}
                        for key, values in (("stock", ["keep", "move"]), ("limit", ["keep", "move"]), ("merge", [True, False])):
                            if rnd.random() < 0.6:
                                body[key] = rnd.choice(values)
                        plan = step("fit_plan", body)
                    elif kind == "undo":
                        step("fit_undo", {"log_no": rnd.choice([1, 1, 2, 3, 4, "1", 99, None])})
                    elif kind == "odd":
                        odd = rnd.choice(["denied", "gone", "zero", "broken", "history"])
                        if odd == "denied":
                            allowed["why"] = "直せません(試験)"
                            step("fit_undo", {"log_no": 1})
                            if plans:
                                step("fit_apply", {"plan_id": plans[-1].name, "real": plans[-1].id})
                            allowed["why"] = None
                        elif odd == "gone":
                            key = rnd.choice(["threshold", "master"])
                            keep, there[key] = there[key], None
                            step("fit_history", {})
                            step("fit_undo", {"log_no": 1})
                            step("fit_plan", {"kind": rnd.choice(["fit", "size"]), "width": w, "length": l, "group": "一般|", "new_width": 999, "new_length": 999, "w_min": 1, "w_max": 2, "l_min": 1, "l_max": 2})
                            there[key] = keep
                        elif odd == "zero":
                            step("fit_find", {"width": rnd.choice([0, "abc", None, ""]), "length": l})
                            step("fit_check", {"plan_id": "無い", "real": "無い", "width": 1, "length": 1})
                        elif odd == "broken":
                            other("threshold", rnd.choice(["UPDATE PalletHabaThreshold SET 入力最大値 = 99999 WHERE CAST(入力最大値 AS INTEGER) = 999999", "ALTER TABLE PalletKetaThreshold RENAME TO しまった表"]))
                            step("fit_plan", {"width": w, "length": l, "w_min": 1, "w_max": 2, "l_min": 1, "l_max": 2})
                            other("threshold", "UPDATE PalletHabaThreshold SET 入力最大値 = 999999 WHERE CAST(入力最大値 AS INTEGER) = 99999"
                                  if "SET" in steps[-2]["sql"] else "ALTER TABLE しまった表 RENAME TO PalletKetaThreshold")
                        else:
                            step("fit_history", {})
                    if plan is None:
                        continue
                    real_id, name = plans[-1].id, plan["id"]
                    if rnd.random() < 0.5:
                        step("fit_check", {"plan_id": name, "real": real_id, "width": w - rnd.randint(0, 40), "length": l - rnd.randint(0, 40)})
                    luck = rnd.random()
                    if luck < 0.12:                   # 見本のあとに、ほかの端末が直した
                        other("threshold", "UPDATE PalletHabaThreshold SET 適合最小値 = 適合最小値 + 1; UPDATE PalletDakeThreshold SET 備考 = 'ほか'")
                    elif luck < 0.2:
                        other("master", "UPDATE PalletMaster SET 備考 = 'ほか'")
                    elif luck < 0.38:                 # 閾値マスタの途中で止まる(記録は書ける/書けない)
                        other("threshold", "".join(f"CREATE TRIGGER x{k} BEFORE {act} ON {t} BEGIN SELECT RAISE(ABORT, '途中で切れた'); END;" for k, (act, t) in enumerate(
                            [(a, t) for a in ("UPDATE", "DELETE", "INSERT") for t in ("PalletHabaThreshold", "PalletDakeThreshold", "PalletSymbolMaster")])))
                        logs = rnd.random() < 0.4 and fs.LOG_TABLE in was["t"]
                        if logs:
                            other("threshold", f'CREATE TRIGGER x9 BEFORE INSERT ON "{fs.LOG_TABLE}" BEGIN SELECT RAISE(ABORT, \'記録も切れた\'); END;')
                        step("fit_apply", {"plan_id": name, "real": real_id})
                        other("threshold", "".join(f"DROP TRIGGER x{k};" for k in range(10 if logs else 9)))
                        if rnd.random() < 0.5:
                            continue
                    if rnd.random() < 0.85:
                        done = step("fit_apply", {"plan_id": name, "real": real_id})
                        if rnd.random() < 0.25:       # 同じ物を2回送る
                            step("fit_apply", {"plan_id": name, "real": real_id})
                        if done and done["log_no"] and rnd.random() < 0.3:
                            step("fit_undo", {"log_no": done["log_no"]})
                            if rnd.random() < 0.5:
                                step("fit_undo", {"log_no": done["log_no"]})
                step("fit_history", {})
            local.close()
            sets.append({"first": first, "steps": [json.dumps(s, ensure_ascii=False) for s in steps]})
    return {"base": base, "sets": sets}



def golden_master(many: int) -> dict:
    """業1 マスタ管理(見る・直す・足す・消す・表を作る/作り直す/消す・列を足す・条件の表を用意する)。共有は試験用に作ったもの。"""
    import random
    import sqlite3
    import tempfile
    from dataclasses import fields
    from datetime import datetime as real
    from types import SimpleNamespace
    from unittest import mock

    from packaging_tool import (access_control, app_config, config, data_sync, db, import_diag, import_specs, kanban_shelves as ks, master_admin as ma, master_common as mc,
                                master_schema as ms, pallet_limit_rules as pl, selection_session, table_bring)
    from packaging_tool.presenters import master as view_of
    from tests.test_fit_setting import make_threshold

    rnd = random.Random(11)
    clock = {"now": real(2026, 11, 1, 8, 0, 0)}

    class Clock(real):
        @classmethod
        def now(cls, tz=None):
            return clock["now"]

    q = lambda n: '"' + n.replace('"', '""') + '"'   # noqa: E731
    local = sqlite3.connect(":memory:")
    local.row_factory = sqlite3.Row
    db.apply_schema(local)
    customer = pl.SEED[0]["取引先名称"]                # 取引先の名前は見本に書かない
    ours = [m.table for m in mc.MANAGED if m.table not in import_specs.THRESHOLD_TABLES]
    words = ["", "a", "ハードボード", "IKボード", "台", "枚", "一般", "4×8", "'x\"", "%", "_", "ｱﾙﾐ", "12"]
    numbers = [0, 1, 7, 12, 850, 999, 1000, 1219, 2438, 2.5, 0.8, -3]

    def source_columns(table):
        info = {r["name"]: r for r in local.execute(f"PRAGMA table_info({q(table)})")}
        return [(src, str(info[loc]["type"]) if loc in info else "TEXT") for loc, src, _c in import_specs.IMPORT_SPECS[table]]

    def build(path, untyped, root_rnd):
        conn = sqlite3.connect(path)
        for table in ours:
            luck = root_rnd.random()
            if luck < 0.12:
                continue                              # まだ無い表
            cols = source_columns(table)
            if luck < 0.22 and table in ms.creatable_tables():
                conn.execute(f"CREATE TABLE {q(table)} (名前違い TEXT, 列 TEXT)")
                conn.execute(f"INSERT INTO {q(table)} VALUES ('大事', 'な値')")
                continue
            if table == pl.TABLE and root_rnd.random() < 0.6:
                gone = {c for c, _k in pl.ADDED_COLUMNS if root_rnd.random() < 0.5}
                cols = [c for c in cols if c[0] not in gone]
                if root_rnd.random() < 0.7:
                    cols.append((pl.OLD_DELIVERY_COLUMN, "TEXT NOT NULL DEFAULT ''"))
            if table == ks.TABLE and root_rnd.random() < 0.6:
                cols = [c for c in cols if c[0] not in ("幅", "丈")]
            if root_rnd.random() < 0.2 and len(cols) > 4:
                cols.pop(root_rnd.randrange(1, len(cols)))
            key = None
            have = {c[0] for c in cols}
            if table in ma.master_columns.EMPTY_TEXT_TABLES and "ID" not in have:
                key = "ID"
            elif "管理番号" not in have:
                key = "管理番号"
            form = ([f"{key} INTEGER PRIMARY KEY" if not untyped else key] if key else []) + [q(c) if untyped else f"{q(c)} {k}" for c, k in cols]
            conn.execute(f"CREATE TABLE {q(table)} ({', '.join(form)})")
            rows = []
            for n in range(root_rnd.randint(0, 9) if table != ks.TABLE else 0):
                row = []
                for c, k in cols:
                    v = None if root_rnd.random() < 0.15 and "NOT NULL" not in k else root_rnd.choice(numbers) if "TEXT" not in k else root_rnd.choice(words)
                    if c == "コード":
                        v = root_rnd.choice(["P-1", "P-2", " P-1 ", "---", "", "P-3"])
                    if c == "位置":
                        v = root_rnd.choice(["", "", "", "A-1"])
                    if c in ("幅", "丈") and table == config.TBL_PALLET_MASTER:
                        v = root_rnd.choice([850, 900.0, 2150])
                    row.append(str(v) if untyped and v is not None else v)
                rows.append(row)
            if table == ks.TABLE and root_rnd.random() < 0.8:
                for seed in root_rnd.sample(list(ks.SEED), min(4, len(ks.SEED))) + [{**ks.SEED[0], "置き場": ks.L1_SHELVES_4_8_68}]:
                    rows.append([seed.get(c) for c, _k in cols])
            names = ([key] if key else []) + [c for c, _k in cols]
            for n, row in enumerate(rows, start=1):
                number = None if untyped and root_rnd.random() < 0.3 else str(n) if untyped else n
                conn.execute(f"INSERT INTO {q(table)} ({', '.join(map(q, names))}) VALUES ({', '.join('?' * len(names))})", ([number] if key else []) + row)
        conn.executescript("""
            CREATE TABLE Form状態管理 (ID INTEGER PRIMARY KEY, 値 TEXT); INSERT INTO Form状態管理 VALUES (1, 'x');
            CREATE TABLE よその表 (a, b); INSERT INTO よその表 VALUES (1, 'x');
            CREATE TABLE 持ってきた (番号 INTEGER PRIMARY KEY, 名前 TEXT NOT NULL, 更新日時 TEXT, 割合 REAL, 必ず INTEGER NOT NULL DEFAULT 3);
            INSERT INTO 持ってきた (名前, 割合) VALUES ('あ', 1.5), ('い', NULL);
            CREATE TABLE 型なし (数, 小数, 文字, 混ざり, 空); INSERT INTO 型なし VALUES (1, 1.5, 'a', 1, NULL), (2, 2, 'b', 'x', NULL);
            CREATE TABLE ツールで足した表 (表 TEXT PRIMARY KEY, 端末 TEXT); INSERT INTO ツールで足した表 VALUES ('持ってきた', 'PC'), ('型なし', 'PC'), ('もう無い', 'PC');
        """)
        conn.commit()
        conn.close()

    def slim(d):
        return {k: v for k, v in d.items() if v not in (None, "", 0, False, [], "asc")}

    shared = []                                       # 何度も出る表・列の説明は1か所に置いて番号で指す

    def once(d):
        if d not in shared:
            shared.append(d)
        return shared.index(d)

    def see(view):
        page = view.page
        return {"tables": [[once({**t.to_dict(), "rows": 0}), t.rows] for t in view.tables], "table": view.table, "source": view.source, "source_note": view.source_note, "source_why": view.source_why,
                "columns": [once(c.to_dict()) for c in view.columns], "page": slim({f.name: getattr(page, f.name) for f in fields(page)})}

    sets, base = [], {}
    with tempfile.TemporaryDirectory() as tmp:
        for i in range(60):
            root = Path(tmp) / f"s{i}"
            root.mkdir()
            untyped = bool(i % 2)
            material, threshold = root / config.MATERIAL_DB_NAME, make_threshold(root / config.THRESHOLD_DB_NAME, untyped=untyped)
            if i % 10 == 9:                           # 閾値の表が足りない・列名が違う
                conn = sqlite3.connect(threshold)
                conn.executescript("DROP TABLE PalletKetaThreshold; DROP TABLE PalletAshiThreshold; CREATE TABLE PalletAshiThreshold (別 TEXT);")
                conn.close()
            build(material, untyped, rnd)
            there = {"material": material, "threshold": threshold}
            why, admin = {"now": None}, {"now": True}
            can = lambda conn, table="": (why["now"] is None, why["now"] or "")   # noqa: E731
            steps, pages = [], {}
            with mock.patch.object(data_sync, "find_material_db", lambda *a, **k: there["material"]), mock.patch.object(data_sync, "find_threshold_db", lambda *a, **k: there["threshold"]), \
                    mock.patch.object(config, "master_db_dir", lambda: root), mock.patch.object(config, "threshold_db_dir", lambda: root), mock.patch.object(app_config, "local_dir", lambda name: root / name), \
                    mock.patch.object(ma, "can_edit", can), mock.patch.object(ms, "can_edit", can), mock.patch.object(ma, "_follow", lambda *a: ""), mock.patch.object(ms, "_follow", lambda *a: ""), \
                    mock.patch.object(db, "now_db_string", lambda: f"{clock['now']:%Y-%m-%d %H:%M:%S}"), mock.patch.object(table_bring, "datetime", Clock), mock.patch("datetime.datetime", Clock), \
                    mock.patch.object(import_diag, "write", lambda text: None), mock.patch.object(access_control, "current_identity", lambda: SimpleNamespace(pc_name="PC-1", login_id="user1")), \
                    mock.patch.object(selection_session, "get_session", lambda conn: SimpleNamespace(admin=admin["now"])):
                was = {"m": share_dump(material), "t": share_dump(threshold)}
                name = "文字" if untyped else "数"
                old = base.setdefault(name, was)
                first = {"base": name} | {k: share_changed(was[k], old[k]) for k in was}

                def step(what, **body):
                    nonlocal was
                    clock["now"] = real(2026, 11, 1, 8, len(steps) % 60, i % 60)
                    entry = {"what": what, "now": db.now_db_string(), "body": enc(body), "refused": why["now"], "admin": admin["now"], "gone": [k for k, v in there.items() if v is None]}
                    table = body.get("table", "")
                    if what != "browse":
                        entry |= {"label": mc.source_label(table), "dir": str(mc.source_dir(table))}
                    try:
                        if what == "browse":
                            view = view_of.browse(local, **body)
                            pages[view.table] = view
                            got = see(view)
                        elif what == "rules":
                            got = {"notes": ms.ensure_rule_tables(local, there["material"])}
                        else:
                            r = {"save": lambda: ma.save_row(local, table, body["key"], body["values"], seen=body["seen"]), "add": lambda: ma.add_row(local, table, body["values"]),
                                 "delete": lambda: ma.delete_row(local, table, body["key"], seen=body["seen"]), "create": lambda: ma.create_table(local, table),
                                 "rebuild": lambda: ma.rebuild_table(local, table), "drop": lambda: ma.drop_table(local, table, confirm=body["confirm"]),
                                 "column": lambda: ma.add_column(local, table, body["name"], body["kind"], body["initial"])}[what]()
                            got = vars(r)
                        entry["got"] = got
                    except OverflowError as exc:
                        entry["raised"] = str(exc)
                    now = {"m": share_dump(material), "t": share_dump(threshold)}
                    entry |= {k: c for k in now if (c := share_changed(now[k], was[k]))}
                    was = now
                    steps.append(json.dumps(entry, ensure_ascii=False).replace(str(root), "{root}").replace(customer, "取引先A"))
                    return entry.get("got")

                def other(sql, file="m"):             # ほかの端末・途中で切れるまね
                    nonlocal was
                    conn = sqlite3.connect({"m": material, "t": threshold}[file])
                    conn.executescript(sql)
                    conn.commit()
                    conn.close()
                    was = {"m": share_dump(material), "t": share_dump(threshold)}
                    steps.append(json.dumps({"what": "sql", "file": file, "sql": sql}, ensure_ascii=False))

                def typed(kind):
                    return rnd.choice({"int": ["12", " 7 ", "3.9", "abc", "", 15, "-4", "１２", "1e3", "nan", "inf", None] + (["1e30"] * 3 if rnd.random() < 0.3 else []),
                                       "real": ["1.5", "2", "x", "", 0.25, "nan", "1_000", "-0.5"]}.get(kind, ["", "あ", " a ", "x'y", 3, True, None, "2026-01-02 00:00:00", "ボード"]))

                def good(kind):
                    return rnd.choice({"int": ["12", 7, "850"], "real": ["1.5", 2]}.get(kind, ["", "あ", "ボード"]))

                step("browse", table="", query="")
                names = ours + list(import_specs.THRESHOLD_TABLES) + ["Form状態管理", "よその表", "持ってきた", "型なし", "無い表", "パレット入出庫履歴"]
                if i == 4:
                    other("INSERT INTO よその表 WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 230) SELECT CASE WHEN x % 7 = 0 THEN 'z' || x WHEN x % 5 = 0 THEN CAST(x AS TEXT) ELSE x END, NULL FROM n")
                    step("browse", table="よその表", sort="a", sort_dir="desc")
                for n in range(26):
                    table = rnd.choice(names)
                    kind = rnd.choice(["browse", "save", "save", "save", "add", "add", "add", "delete", "delete", "create", "rebuild", "column", "column", "drop", "rules", "odd"])
                    if kind in ("browse", "save", "delete", "add"):
                        look = {}
                        if kind == "browse":
                            look = {"query": rnd.choice(["", "", " a ", "1", "%", "ボード", "無い字"]), "sort": rnd.choice(["", "幅", "丈", "コード", "備考", "ボード幅", "数", "混ざり", "無い列"]),
                                    "sort_dir": rnd.choice(["asc", "desc", "x"]), "dupes": rnd.random() < 0.3}
                            if rnd.random() < 0.3:
                                table = config.TBL_PALLET_MASTER
                        step("browse", table=table, **look)
                    view = pages.get(table)
                    rows = [dict(r) for r in view.page.rows] if view and view.page.rows else []
                    cols = [c for c in view.columns] if view else []
                    row = rnd.choice(rows) if rows else {mc.ROW_KEY: rnd.choice([1, 99])}
                    key = row[mc.ROW_KEY]
                    seen = None if rnd.random() < 0.15 else {k: v for k, v in row.items()}
                    if seen and rnd.random() < 0.12:
                        seen[rnd.choice(list(seen))] = "ちがう"
                    stop = rnd.random() < 0.08 and table in was["m"] and kind in ("save", "add", "delete")
                    if stop:
                        act = {"save": "UPDATE", "add": "INSERT", "delete": "DELETE"}[kind]
                        other(f"CREATE TRIGGER x1 BEFORE {act} ON {q(table)} BEGIN SELECT RAISE(ABORT, '途中で切れた'); END;")
                    if kind == "save":
                        free = [c for c in cols if not c.locked_edit] if rnd.random() < 0.8 else cols
                        picks = rnd.sample(free, min(len(free), rnd.randint(0, 3)))
                        values = {c.name: (good if rnd.random() < 0.7 else typed)(c.kind) for c in picks}
                        if rnd.random() < 0.1:
                            values["無い列"] = "x"
                        if rnd.random() < 0.15:       # 触らせない列も全部、いまの値のまま送る古い画面
                            values |= {c.name: row.get(c.name) if row.get(c.name) is not None else "" for c in cols if c.locked_edit}
                        step("save", table=table, key=rnd.choice([key, str(key)]), values=values, seen=seen)
                        if rnd.random() < 0.3:        # 同じ物を2回送る
                            step("save", table=table, key=key, values=values, seen=seen)
                    elif kind == "add":
                        bad = rnd.random() < 0.3
                        values = {c.name: (typed if bad else good)(c.kind) for c in cols if c.required or rnd.random() < 0.6}
                        step("add", table=table, values=values)
                    elif kind == "delete":
                        step("delete", table=table, key=key, seen=seen)
                        if rnd.random() < 0.3:
                            step("delete", table=table, key=key, seen=seen)
                    elif kind == "create":
                        lack = [t for t in sorted(ms.creatable_tables()) if t not in was["m"] and t not in was["t"]]
                        table = rnd.choice(lack) if lack and rnd.random() < 0.7 else rnd.choice(sorted(ms.creatable_tables())) if rnd.random() < 0.5 else table
                        step("create", table=table)
                        if rnd.random() < 0.3:
                            step("create", table=table)
                    elif kind == "rebuild":
                        odd = [t for t in was["m"] if "名前違い" in was["m"][t]["ddl"] and "_旧_" not in t]
                        if odd and rnd.random() < 0.6:
                            table = odd[0]
                            step("browse", table=table)
                            step("add", table=table, values={})
                        step("rebuild", table=table)
                    elif kind == "column":
                        if rnd.random() < 0.15 and table in was["m"]:
                            other(f"CREATE TRIGGER IF NOT EXISTS x1 BEFORE UPDATE ON {q(table)} BEGIN SELECT RAISE(ABORT, '途中で切れた'); END;")
                            stop = True
                        name = rnd.choice(["足した列", "足した列2", " 予備 ", "Code", "code", "", "a.b", "x[y]\n", "rowid", "__行", "長" * 41, None, "備考"])
                        step("column", table=table, name=name, kind=rnd.choice(["text", "int", "real", "", "blob", None]), initial=rnd.choice(["", "", "5", "1.5", "abc", None, 3, "1e30"]))
                        step("browse", table=table)
                    elif kind == "drop":
                        table = rnd.choice([table, "よその表", "持ってきた", "型なし", ""])
                        admin["now"] = rnd.random() < 0.85
                        step("drop", table=table, confirm=rnd.choice([table, table, f" {table} ", "違う"]))
                        admin["now"] = True
                    elif kind == "rules":
                        if rnd.random() < 0.3 and ks.TABLE in was["m"]:
                            other(f"CREATE TRIGGER IF NOT EXISTS x1 BEFORE {rnd.choice(['UPDATE', 'INSERT'])} ON {q(ks.TABLE)} BEGIN SELECT RAISE(ABORT, '途中で切れた'); END;")
                            stop = True
                        step("rules")
                        if rnd.random() < 0.4:
                            step("rules")
                    elif kind == "odd":
                        if rnd.random() < 0.5:
                            why["now"] = "直せません(試験)"
                            for what in ("save", "delete"):
                                step(what, table=table, key=1, values={"備考": "x"}, seen=None)
                            step("create", table=table)
                            why["now"] = None
                        else:
                            gone = rnd.choice(["material", "threshold"])
                            keep, there[gone] = there[gone], None
                            step("browse", table=rnd.choice([table, "PalletDakeThreshold"]))
                            for t in (table, rnd.choice(list(import_specs.THRESHOLD_TABLES))):
                                step("add", table=t, values={"備考": "x"})
                                step("create", table=t)
                                step("rebuild", table=t)
                                step("column", table=t, name="a", kind="text", initial="")
                            there[gone] = keep
                    if stop:
                        other("DROP TRIGGER IF EXISTS x1;")
            sets.append({"first": first, "steps": steps})
    local.close()
    text = json.dumps({"base": base, "shared": [json.dumps(d, ensure_ascii=False) for d in shared], "sets": sets}, ensure_ascii=False).replace(customer, "取引先A")
    return json.loads(text)


# 業4・業5 ボードの選定・自動配置・敷き詰め(計算だけ。画面につなぐ前の部品)
BOARD_POOL = [(1000, 2000), (1250, 2500), (1030, 1520), (450, 1520), (100, 2000), (100, 2500), (30, 2500), (50, 1600), (1250, 1250), (1100, 1100), (915, 1830), (1220, 2440), (1520, 2500),
              (1000, 1000), (600, 2500), (300, 1520), (250, 1250), (820, 1520), (1500, 1800), (700, 1000), (1350, 2200), (500, 1030), (200, 1000), (400, 1250), (1030, 1030), (2000, 1000)]


def golden_boards(many: int = 0) -> dict:
    """在庫の組 × パレット・製品・決まり。選定の結果の全部と、それを置いた図・敷き詰めの3案と置いた図。

    途中の判断の記録は画面の選定ログにも出るので、並びごと比べる(量が多いので行数と crc32。文まで見るときは PT_GOLDEN_LOGS=1)。
    """
    import logging
    import random
    import zlib
    from dataclasses import astuple
    from packaging_tool import board_scoring as bs, board_selection_algorithm as al, board_selection_service as sv, location_service as loc, placement_algorithm as pa, tiling_algorithm as ti
    from packaging_tool.models import BoardModel
    rnd = random.Random(20270104)
    row = lambda b: [b.width, b.length, b.count, b.tag]                                          # noqa: E731
    cuts = lambda d: [[k, v] for k, v in d.items()]                                              # noqa: E731
    placed = lambda p: [p.id, p.width, p.length, p.instance_id, p.x, p.y, p.board_category, p.original_width, p.original_length, p.is_fill_board]   # noqa: E731

    def plan(ctx):
        return {"placed": [placed(p) for p in ctx.placed], "lower_order": [row(b) for b in ctx.lower_order], "upper_order": [row(b) for b in ctx.upper_order],
                "cut_info": cuts(ctx.cut_info), "unplaced": [u.label() for u in ctx.unplaced], "trimmed": [t.label() for t in ctx.trimmed]}
    stocks = []
    for n in range(40):
        rows = [list(x) for x in rnd.sample(BOARD_POOL, rnd.choice([0, 1, 2, 4, 7, 10, 14, 18, 22] if n > 8 else [22, 26]))]
        for r in rows:
            if rnd.random() < .12:
                r.reverse()
        rows += [[rnd.randrange(20, 2600), rnd.randrange(20, 2600)] for _ in range(rnd.choice([0, 0, 1, 3]))]
        rows += [list(r) for r in rows[:rnd.choice([0, 0, 1])]]
        rows.sort(key=lambda r: r[0])
        dist = {}
        for w, l in rows:
            key = f"{min(w, l)}x{max(w, l)}"
            dist.setdefault(key, rnd.choice([None, 0, rnd.randrange(1, 900), rnd.randrange(1, 900) / 7, 1500.5]))
        stocks.append({"rows": [r + [rnd.random() < .25] for r in rows], "dist": dist})
    cases = []
    lines: list = []
    real = loc.find_nearest_shelf_for_board

    class Keep(logging.Handler):
        def emit(self, record):
            lines.append(record.name.removeprefix("packaging_tool.") + "|" + record.getMessage())
    keep, root = Keep(logging.DEBUG), logging.getLogger("packaging_tool")
    from packaging_tool import logging_utils
    logging_utils.configure_logging()
    others = root.handlers[:]
    root.handlers[:] = [keep]
    was = root.manager.disable
    logging.disable(logging.NOTSET)
    try:
        for n in range(many or 450):
            lines.clear()
            at = rnd.randrange(len(stocks)) if rnd.random() < .5 else rnd.randrange(9)
            stock = stocks[at]
            pw, pl = rnd.choice([(1100, 1100), (1250, 2500), (1540, 2550), (1050, 2050), (rnd.randrange(300, 2000), rnd.randrange(300, 3200)), (rnd.randrange(700, 1700), rnd.randrange(900, 2700))])
            kind = rnd.randrange(8)
            w, l = [(rnd.randrange(996, 1007), rnd.randrange(1996, 2007)), (rnd.randrange(1247, 1257), rnd.randrange(2498, 2507)), (rnd.randrange(1497, 1537), rnd.randrange(2498, 2507))][kind] if kind < 3 and rnd.random() < .5 \
                else (max(50, pw - rnd.randrange(0, 200)), max(50, pl - rnd.randrange(0, 300)))
            flags = {"stock_aware": rnd.random() < .4, "is_protec_mode": rnd.random() < .18, "is_protec_1p1216": rnd.random() < .3, "last_hosozai": rnd.choice(["", "", "", "アングル", "一致なし", "松板"])}
            with_map = rnd.random() < .6
            boards = [BoardModel(width=r[0], length=r[1], stock_low=r[2]) for r in stock["rows"]]
            palette, product = sv.apply_pallet_size(str(pw), str(pl))[1], sv.ProductSize(width=w, length=l)
            loc.find_nearest_shelf_for_board = lambda _c, a, b, *_x, **_k: (lambda d: loc.NearestShelfResult(None if d is None else "棚", d or 0.0, 1))(stock["dist"][f"{min(a, b)}x{max(a, b)}"])
            maps = bs.build_selection_fatigue_maps(None, boards, "", pallet_width=pw, pallet_length=pl, product_width=w, product_length=l) if with_map else (None, None)
            got = al.select_boards(boards, palette, product, fatigue_map_lower=maps[0], fatigue_map_upper=maps[1], **flags)
            r, lo, up = got.result, got.result.lower_result, got.result.upper_result
            tally = lambda t: [t.distance, t.carry, t.cut, t.sheets, t.cuts, t.low, t.text()]    # noqa: E731
            out = {"lower": [row(b) for b in r.lower], "upper": [row(b) for b in r.upper], "cut_info": cuts(r.cut_info), "length_cut_info": cuts(r.length_cut_info), "length_cut_count": cuts(r.length_cut_count),
                   "lower_result": [*astuple(lo.state)[:5], cuts(lo.state.cut_info), lo.post_fill_max_w, lo.needs_wide_cut, lo.needs_narrow, lo.wide_fallback, cuts(lo.length_cut_info), list(astuple(lo.protec_result))],
                   "upper_result": [up.mode, up.narrow_pallet, up.needs_wide_cut, up.wide_fallback, cuts(up.cut_info), cuts(up.length_cut_info), list(astuple(up.protec_result))],
                   "choice": None if got.choice is None else [tally(got.choice.normal), tally(got.choice.fatigue), got.choice.used_fatigue, got.choice.compared, got.choice.why],
                   "low": [sorted(list(x) for x in got.low_sizes), got.avoided_low, list(got.low_used)]}
            case = {"stock": at, "palette": [pw, pl], "product": [w, l], "flags": list(flags.values()), "map": with_map, "out": out}
            # そのまま置く・手で足した行(タグなし)を混ぜて置く
            lower, upper = list(r.lower), list(r.upper)
            if rnd.random() < .35 and boards:
                for side in (lower, upper):
                    for _ in range(rnd.choice([0, 1, 2])):
                        b = rnd.choice(boards)
                        side.insert(rnd.randrange(len(side) + 1), sv.SelectedBoard(width=b.width, length=b.length, count=rnd.randrange(1, 4), tag=rnd.choice(["", "", "主", "丈補填", "幅補填", "カット前提"])))
            case["placing"] = [[row(b) for b in lower], [row(b) for b in upper]]
            narrow = [lo.needs_narrow, up.narrow_pallet]
            case["plan"] = plan(pa.auto_place_boards(lower, upper, palette, product, narrow_lower=narrow[0], narrow_upper=narrow[1], protec_result=lo.protec_result, is_protec_mode=flags["is_protec_mode"],
                                                     is_1p1216=flags["is_protec_1p1216"]))
            hand = [sv.SelectedBoard(width=b.width, length=b.length, count=1, tag=rnd.choice(["", "主", "", "カット前提"])) for b in rnd.sample(boards, min(len(boards), 2))]
            case["hand"] = [row(b) for b in hand]
            case["hand_out"] = [list(astuple(al.apply_protec_rules_to_lower_list(hand, product, palette, is_1p1216=flags["is_protec_1p1216"]))), [row(b) for b in hand]]
            info, count = al.recalc_length_cut_info(lower, upper, palette, product)
            case["recalc"] = [cuts(info), cuts(count)]
            if n % 5 == 0:
                case["tiling"] = []
                for is_upper, share in ((True, False), (True, True), (False, False)):
                    sku = ti.build_stock(boards)
                    cands = ti.solve_tiling(sku, ti.get_bounds(is_upper, share, product, palette))
                    axes = []
                    for c in ti.pick_axes(cands):
                        if c is None:
                            axes.append(None)
                            continue
                        ctx = pa.PlacementContext(palette=palette, product=product)
                        ti.place_tiling_boards(ctx, c, "上用" if is_upper else "下用")
                        axes.append([json.loads(json.dumps(ti.cand_signature(c))), c.cuts, c.board_count, c.type_count, c.tier, c.tot_w, c.tot_l, c.over_w, c.over_l, [row(b) for b in ti.cand_to_selected(c)], [placed(p) for p in ctx.placed]])
                    case["tiling"].append([len(cands), axes])
            case["log"] = [len(lines), zlib.crc32("\n".join(lines).encode())]
            if os.environ.get("PT_GOLDEN_LOGS"):
                case["log_text"] = lines[:]
            cases.append(case)
    finally:
        loc.find_nearest_shelf_for_board = real
        root.handlers[:] = others
        logging.disable(was)
    return {"stocks": stocks, "cases": cases}


def golden_supplies(many: int = 0) -> dict:
    """業4 資材選択の部品: パレットの一覧・絞り込み・自動選定(選定ログごと)・アングル・棚・在庫考慮・保護材・プロテック・限定・裸梱包・寸法の受け付け。"""
    import logging
    import sqlite3
    import zlib
    from dataclasses import astuple, asdict

    from packaging_tool import (angle_service as an, board_selection_service as bs, db, floor_plan as fp, kanban_shelves as ks, location_service as lo, logging_utils, map_data as md, material_service as ms,
                                pallet_limit_rules as pl, protec_rules as pr, special_packaging as sp, user_log as ul)
    rnd = random.Random(20270105)
    pick = rnd.choice
    spec = ["1P1216", "1P1211", "1P1125", "1P1255", " 1p1255", "1P1185", "1P0113", "1P0001", "", "1P9999"]
    labels = ["lblItem1", "lblItem2", "lblItem3", "lblItem4", "lblItem14", "lblItem15", "lblItem17", "lblItem23", "lblItem31", "lblItem99", "拠点L1", "拠点 仮置き", "拠点", " lblItem7 ", "", "LVC"]
    label = lambda: ",".join(pick(labels) for _ in range(pick([0, 1, 1, 2, 3])))                # noqa: E731
    dims = [(600, 900), (1000, 2000), (1219, 2438), (1525, 3050), (1250, 2500), (1300, 1300), (914, 1829), (1550, 3080), (750, 1050), (1000, 1000)]
    texts = ["1000", "1219.9", " 600 ", "", "abc", "nan", "1e3", "-5", "0", "１０００", "2000", "1525", "3050"]
    plan_data = fp.load(fp.DEFAULT_PATH).to_dict()
    lines: list = []
    names = ("special_packaging", "material_service", "angle_service", "location_service", "board_selection_service", "pallet_limit_rules", "protec_rules", "kanban_shelves")

    class Keep(logging.Handler):
        def emit(self, record):
            name = record.name.removeprefix("packaging_tool.")
            if name in names:
                lines.append(name + "|" + record.getMessage())
    logging_utils.configure_logging()
    root = logging.getLogger("packaging_tool")
    others, was = root.handlers[:], root.manager.disable
    root.handlers[:] = [Keep(logging.DEBUG)]
    logging.disable(logging.NOTSET)
    seal = lambda rows: [len(rows), zlib.crc32("\n".join(rows).encode())] + ([list(rows)] if os.environ.get("PT_GOLDEN_LOGS") else [])   # noqa: E731
    pallet = lambda r: None if r is None else [*list(astuple(r)), r.list_label]                  # noqa: E731
    sets = []
    real = fp.load
    try:
        for n in range(many or 40):
            conn = sqlite3.connect(":memory:")
            conn.row_factory = sqlite3.Row
            db.apply_schema(conn)
            plan = fp.FloorPlan.from_dict(json.loads(json.dumps(plan_data)))
            if n % 4 == 1:
                plan.base_points.append(md.MapItem("仮置き", 10.5, 20.25))
                plan.base_points[:] = [b for b in plan.base_points if b.name != "HVC"]
                plan.items = plan.items[:20]
            fp.load = lambda path=None, _p=plan: _p
            put = []

            def add(table, **row):
                put.append([table, {k: enc(v) for k, v in row.items()}])
                conn.execute(f'INSERT INTO "{table}" ({", ".join(chr(34) + k + chr(34) for k in row)}) VALUES ({", ".join("?" * len(row))})', list(row.values()))  # noqa: B023

            def run(sql):
                put.append([None, sql])
                conn.execute(sql)                                                               # noqa: B023
            run("UPDATE パレット限定条件 SET 取引先名称 = '取引先A'")
            for _ in range(pick([0, 3, 12, 25, 40, 40])):
                w, l = pick(dims)
                if rnd.random() < .3:
                    w, l = w + rnd.randrange(-60, 60), l + rnd.randrange(-60, 60)
                a, b = rnd.randrange(5, 120), rnd.randrange(5, 160)
                r = {"巾適合min": w - a, "巾適合max": w - 10, "丈適合min": l - b, "丈適合max": l - 10}
                if rnd.random() < .12:
                    r.update(pick([{"巾適合min": 0}, {"巾適合max": w - 200}, {"丈適合max": l + 60}, {"丈適合min": l + 100}, {"巾適合max": w + 30, "丈適合max": l + 30}]))
                add("PalletMaster", 幅=pick([w] * 30 + [0]), 丈=l, 業界=pick(["一般", "一般", "一般", "", "5×10", "5×10", "4×8", "タイト", "スカシ", "全面"]), 記号=pick(["", "C1", "強度UP", "強度UP ﾊﾟﾚｯﾄ台 薄板用", "EX2", " ex ", "P7"]),
                    位置="", 桁数=pick([0, 2, 3, 5, 4]), 脚数=pick([0, 2, 3, 4]), コード=pick(["", "", "11111", "22222", "単価表のマトリックス", " 33333 "]), 単位=pick(["台", "台", "台", "枚", "", " 台 "]), 備考=pick(["", "C1", "薄板用"]), 更新日時="", **r)
            for _ in range(pick([0, 5, 20])):
                w, l = pick(dims)
                add("BoardMaster", ボード幅=pick([w, w, l]), ボード丈=pick([l, l, w, 0]), ボードタイプ=pick(["ハードボード", "ハードボード", "IKボード", "プロテックボード", "拠点", "その他"]), データラベル=label())
            for _ in range(pick([0, 2, 6, 9])):
                add("CornerboardMaster", アングル丈=pick([0, 300, 500, 800, 1000, 1050, 1219, 1500, 2000, 2500, 3050, rnd.randrange(200, 3200)]), データラベル=label())
            for table in ("看板_L1", "看板_LVC", "看板_HVC", "看板_大板小板", "看板_コイル"):
                for _ in range(pick([0, 2, 5])):
                    w, l = pick(dims)
                    add(table, 資材=pick(["ハードボード", "ハードボード", "IKボード", "ハードボード(大板棚)", "ハードボード（大板棚） ", "(注記)", "ハードボード(a(b)", "ほか"]),
                        サイズ=pick([f"{w}×{l}", f"{l}x{w}:10枚", "１０００×２０００", "細", "", f" {w} {l}"]), 欲=pick(["", "〇", "〇"]), 不=pick(["", "", "〇"]))
            for _ in range(pick([0, 1, 3])):
                w, l = pick(dims)
                add("看板置き場", 看板=pick(["看板_L1", "看板_コイル", " 看板_HVC"]), 資材の注記=pick(["", "大板棚", "b"]), 置き場=label(), 幅=pick([None, w]), 丈=pick([None, l]), 有効=pick([1, 1, 0]), 並び順=rnd.randrange(50))
            for _ in range(pick([0, 2, 5])):
                add("梱包保護材", 材質=pick([None, "", "*50*", "5052", "1*,≠1100", "≠*75S", "Ａ５０"]), 調質=pick([None, "", "H*", "≠O", "*", "*2"]), 用途コード=pick([None, "", "A,B", "≠A,≠B", "*ｰ1"]),
                    板厚下=pick([None, 0, 1.5]), 板厚上=pick([None, 0, 6.0]), 板幅下=pick([None, 900]), 板幅上=pick([None, 1300]), 板丈下=pick([None, 0]), 板丈上=pick([None, 2500]), 使用保護材=pick(["松板", "アングル", "ラワン", ""]))
            for _ in range(pick([0, 3, 8])):
                add("松板角材", 品名=pick(["溝切角材", "松板"]), 厚=pick([75, 24, 24.0]), 幅=pick([75, 120]), 丈min=pick([0, 500, 940]), 丈max=pick([1000, 1700, 3000]), コード=pick([None, "", "K1", "K2"]), 単位=pick([None, "本", "枚"]), 備考=pick([None, "", " 長い "]))
            for _ in range(pick([0, 2])):
                add("プロテック条件", 包装仕様NO=pick(spec), オーダー厚_最小=pick([None, 2.5]), オーダー厚_最大=pick([None, 2.5, 9.25]), オーダー幅_最小=pick([None, 0]), オーダー幅_最大=pick([None, 1300]), 有効=pick([1, 1, 0]), 並び順=rnd.randrange(50))
            for _ in range(pick([0, 2, 3])):
                w, l = pick(dims)
                add("パレット限定条件", 包装仕様NO=pick(spec[:7]), 取引先名称=pick(["", "取引先A", " B "]), 納入先名称=pick(["", "", "倉庫"]), 製造板幅_最小=pick([None, 900.0]), 製造板幅_最大=pick([None, 900.0, 1400.5]), オーダー板厚_最小=pick([None, 3.0]),
                    オーダー板丈_最大=pick([None, 2500.0]), 業界=pick(["", "タイト", "一般"]), パレット幅=pick([w, w, 0]), パレット丈=l, 有効=1, 並び順=rnd.randrange(50))
            if n % 15 == 7:
                for t in ("プロテック条件", "看板置き場", "パレット限定条件", "松板角材"):
                    run(f"DROP TABLE {t}")
            conn.commit()
            asks = []

            def ask(what, args, got):
                asks.append([what, args, got, seal(lines)])                                     # noqa: B023
                lines.clear()
            lines.clear()
            ask("規則", [], [[[r.spec, r.describe()] for r in pr.load(conn)], [[r.spec, r.describe()] for r in pl.load(conn)],
                             [[r.kanban, r.note, sorted(r.shelves), r.size] for r in ks.load(conn)]])
            limits = [None]
            for _ in range(8):
                name, at, w, l = pick(spec), pick(["", "取引先A", "株)B C", "倉庫"]), pick([900.0, 1245.0, 1300.7, 0]), pick([1245.0, 2000.0, 0])
                order = pick([(0, 0, 0), (2.5, 1200.0, 2400.0), (12.0, 1078.0, 2335.0), (3.0, 1245.0, 1245.0), (9.25, 1300.0, 2500.0)])
                forced = rnd.random() < .2
                st = sp.protec_state(name, thickness=order[0], width=order[1], length=order[2], rules=pr.load(conn), forced=forced)
                lim = sp.check_1p1185_mode(name, at, w, l, rules=pl.load(conn), order_size=order, delivery_name=at)
                if lim:
                    limits.append(lim)
                ask("判定", [name, at, [enc(float(w)), enc(float(l))], [enc(float(v)) for v in order], forced], [st.is_protec, st.is_1p1216, st.rule, st.board_type, asdict(lim) if lim else None, [r.describe() for r in pr.specs_with_size(pr.load(conn), name)]])
            for _ in range(8):
                flags = {"show_all": rnd.random() < .3, "ex_only": rnd.random() < .25, "is_ex_order": rnd.random() < .3, "last_hosozai": pick(["", "アングル", "松板", "一致なし"]), "is_1p1185_mode": pick(limits) if rnd.random() < .3 else sp.Mode1P1185State()}
                flags["is_1p1185_mode"] = flags["is_1p1185_mode"] or sp.Mode1P1185State()
                two, thick = rnd.random() < .4, pick([None, 6.0, 13.0, 20.5])
                sent = [flags["show_all"], flags["ex_only"], flags["is_ex_order"], two, flags["last_hosozai"], asdict(flags["is_1p1185_mode"]) if flags["is_1p1185_mode"] else None, enc(thick)]
                w, l = pick(dims)
                w, l = w - rnd.randrange(8, 60), l - rnd.randrange(8, 80)
                if rnd.random() < .25:
                    w, l = l, w
                if two and rnd.random() < .7:
                    w, l = pick([(w // 2, l), (w, l // 2)])
                w, l = (str(w), str(l)) if rnd.random() < .85 else (pick(texts), pick(texts))
                ulog = ul.UserLog()
                got = bs.auto_select_pallet(conn, product_width_text=w, product_length_text=l, two_stack=two, manufactured_thickness=thick, user_log=ulog, **flags)
                ask("自動", [w, l, sent], [list(astuple(got)), seal([f"{int(e.emphasis)}{e.area}|{e.text}" for e in ulog.entries])])
                for a, b in ((w, l), pick([(w, ""), ("", l), ("x", "")])):
                    ulog = ul.UserLog()
                    got = bs.list_pallets_by_product_dims(conn, product_width_text=a, product_length_text=b, two_stack=two, manufactured_thickness=thick, user_log=ulog, **flags)
                    ask("絞り込み", [a, b, sent], [[pallet(r) for r in got], seal([f"{int(e.emphasis)}{e.area}|{e.text}" for e in ulog.entries])])
                a, b = pick(texts), pick(texts)
                ask("直接", [a, b, sent], [pallet(r) for r in bs.search_pallet_direct(conn, pallet_width_text=a, pallet_length_text=b, **flags)])
            pool = conn.execute("SELECT * FROM PalletMaster").fetchall()
            for _ in range(8 if pool else 1):
                r = pick(pool) if pool else {"幅": 1, "丈": 2, "記号": "", "管理番号": 1, "コード": "", "単位": "", "業界": ""}
                row_id, mark, hoso, ex = pick([None, r["管理番号"], 3, 0]), pick([r["記号"], "C1"]), pick(["", "松板"]), rnd.random() < .3
                got = bs.find_pallet_row(conn, r["幅"], r["丈"], mark, row_id=row_id, last_hosozai=hoso, is_ex_order=ex)
                from packaging_tool.pallet_list import refind_pallet_row
                again = None
                if got is not None:
                    got.rotated, got.two_stack, got.code = True, "幅2山", pick([got.code, "11111", "", "99"])
                    again = refind_pallet_row(conn, got)
                ask("引く", [r["幅"], r["丈"], mark, row_id, hoso, ex], [pallet(got), pallet(again)])
            angles = an.load_all_angle_lengths(conn)
            bases = ["L-1", "l1", "HVC", "仮置き", "無い"]
            for _ in range(14):
                length, pw, base = pick([rnd.randrange(100, 3200), rnd.randrange(2500, 7000), 1000, 2500]), pick([(0, 0), pick(dims), pick(dims)]), pick(bases)
                legs = an.get_leg_count(conn, *pw)
                fat = lo.build_angle_fatigue_map(conn, angles, base)
                show = lambda r: [list(r.angles), r.total_len, r.overlap, r.need_cut, r.info]   # noqa: E731
                best = an.select_angles_lowest_fatigue(length, angles, pw[1], legs, fat)
                ask("アングル", [length, list(pw), base], [angles, legs, sorted([int(k), v] for k, v in fat.items()), show(an.select_angles(length, angles, pw[1], legs)), show(best[0]), enc(best[1]), enc(best[2])])
            near = lambda r: [r.shelf_name, r.distance, r.candidate_count, list(r.skipped)]     # noqa: E731
            ask("拠点", [], [lo.base_point_names(conn), lo.unplaced_base_points(conn), lo.stale_plan_bases(conn, fp.base_points()), lo.unplaced_data_labels(conn), {k: sorted(v) for k, v in sorted(lo.label_categories(conn).items())}])
            stock = ms.build_board_stock_map(conn)
            ask("在庫", [], [sorted([k, v == "低"] for k, v in stock.items()), sorted([k, sorted(v)] for k, v in stock.out_shelves.items())])
            for kind in ["", *bs.list_board_types(conn), "無い"]:
                ask("ボード", [kind], [bs.list_board_types(conn), [[r.id, r.width, r.length, r.board_type, r.stock_low] for r in bs.list_available_boards(conn, kind, stock_map=stock)]])
            for _ in range(6):
                (w, l), kind, base, skip = pick(dims), pick(["", "ハードボード"]), pick(bases), rnd.sample(labels, 4)
                a, b = pick([(w, l), (w, None), (None, l), (None, None)])
                ask("棚", [w, l, kind, base, skip, a, b, skip[0]], [near(lo.find_nearest_shelf_for_board(conn, w, l, base, kind, skip=skip)), [[h.kind, near(h.nearest), h.matched_sizes] for h in lo.find_shelves_by_size(conn, a, b, base, kind)],
                                                                    [list(astuple(m)) for m in lo.materials_at_label(conn, skip[0])]])
            for _ in range(8):
                args = [pick(spec), pick(["5052", "1100", "A75S", "50", ""]), pick(["H32", "O", "", "H2"]), pick(["A", "B", "X-1", ""]), *(float(v) for v in (pick([0, 1.5, 3, 9]), pick([0, 900, 1200]), pick([0, 2000, 3000])))]
                ask("保護材", [enc(a) for a in args], ms.get_upper_part_material(conn, pack=args[0], zai=args[1], tyo=args[2], you=args[3], atu=args[4], hab=args[5], tak=args[6]))
            for _ in range(5):
                w, l = pick([(0, 1000), (rnd.randrange(400, 2600), rnd.randrange(400, 3000)), (900, 949), (900, 950), (900, 1800), (900, 2401)])
                m = sp.load_materials(conn, w, l)
                hit = lambda h: [h.found, h.info, h.code, h.unit, h.is_ok, h.full_info, h.cell_text]   # noqa: E731
                ask("裸梱包", [w, l], [m.a_value, m.kakuzai_length, m.base_kakuzai, m.base_matsuita, hit(m.kakuzai), hit(m.matsuita), m.kakuzai_label, m.matsuita_label, m.tip_text])
            for _ in range(6):
                (pw, pl_), two, turn = pick(dims), rnd.random() < .5, pick(["", "幅", "丈"])
                w, l = pick([(str(pw - 5), str(pl_ - 3)), (str(pl_ - 3), str(pw)), (str(pw // 2), str(pl_)), (pick(texts), pick(texts))])
                res, palette = bs.apply_pallet_size(pick([str(pw)] * 4 + texts), str(pl_))
                back = bs.apply_product_size(w, l, palette, two_stack=two, stack_dir=turn)
                ask("寸法", [str(palette.width) if palette.is_set else None, str(pl_), w, l, two, turn], [res.message if palette.is_set else None, [back[0].ok, back[0].message, back[0].reason], [back[1].width, back[1].length], back[2], palette.max_width, palette.max_length])
            sets.append({"put": put, "plan": n % 4 == 1, "asks": asks})
            conn.close()
    finally:
        fp.load = real
        root.handlers[:] = others
        logging.disable(was)
    lists = ["", "*", "**", "*a*", "a*", "*a", "a", "≠a", "≠*a*", "≠a*", "b,≠a", " a , b ", "≠", ",", "≠a,b", "*あ*", "あ*", "≠*あ"]
    finds = [[t, v, ms.find_in_list(t, v)] for t in lists for v in ("", "a", "b", "xa", "ax", "xax", "あ", "いあう", "いあ")]
    arr = []
    for _ in range(60):
        boxes = {f"棚{i}": tuple(float(rnd.randrange(0, 60)) / 4 for _ in range(4)) for i in rnd.sample(range(9), rnd.randrange(0, 6))}
        op = pick(sorted(md.ARRANGE_OPS))
        arr.append([[[k, list(v)] for k, v in boxes.items()], op, [[k, list(v)] for k, v in md.arrange(boxes, op).items()], md.ARRANGE_LABELS[op]])
    clamp = []
    for _ in range(40):
        v = [rnd.uniform(-20, 1200) for _ in range(6)]
        clamp.append([v, list(md.clamp_size(*v[:4])), md.clamp_scale(v[0] / 50), list(md.clamp_point(*v)), round(v[0], 1), round(v[1], 3)])
    return {"sets": sets, "finds": finds, "arrange": arr, "clamp": clamp}


GOLDENS = {
    "土1_読み替え.json": golden_import_values,
    "土2_取り込み元.json": golden_sources,
    "土2_選び方.json": golden_pick,
    "土3_手元DB.json": golden_local_db,
    "土3_読み書き.json": golden_kit,
    "土4_ログ.json": golden_logs,
    "土5_設定.json": golden_settings,
    "土6_書き戻し.json": golden_writeback,
    "業10_メモ.json": golden_memo,
    "業9_包装仕様書.json": golden_spec,
    "業11_日報.json": golden_nippou,
    "業8_コメント.json": golden_comments,
    "業8_発注.json": golden_warehouse,
    "業2_取り込み.json": golden_import,
    "業6_適合範囲.json": golden_fit_ranges,
    "業6_適合設定.json": golden_fit_setting,
    "業3_予定ロット.json": golden_lot_plans,
    "業1_マスタ管理.json": golden_master,
    "業4_選定と配置.json": golden_boards,
    "業4_資材.json": golden_supplies,
}


def build(many: int) -> dict:
    return {name: fn(many) for name, fn in GOLDENS.items()}


def dump(data) -> str:
    return json.dumps(data, ensure_ascii=False, indent=1) + "\n"


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--many", action="store_true")
    ap.add_argument("--out")
    args = ap.parse_args(argv)
    out = Path(args.out) if args.out else OUT
    made = build(20000 if args.many else 0)
    if args.check:
        bad = [name for name, data in made.items()
               if not (OUT / name).is_file() or (OUT / name).read_text(encoding="utf-8").replace("\r\n", "\n") != dump(data)]
        for name, make in DATA_FILES.items():
            data_file = DATA / name
            if not data_file.is_file() or data_file.read_text(encoding="utf-8").replace("\r\n", "\n") != dump(make()):
                bad.append(f"data/{name}(Rust の側のデータ)")
        for name in bad:
            print("見本と Python の答えが違います:", name)
            if name in made and (OUT / name).is_file():
                old, new = (OUT / name).read_text(encoding="utf-8").replace("\r\n", "\n"), dump(made[name])
                at = next((i for i, (x, y) in enumerate(zip(old, new)) if x != y), min(len(old), len(new)))
                print(f"  {at} 文字目から  見本: …{old[max(0, at - 120):at + 200]}\n  いま: …{new[max(0, at - 120):at + 200]}")
        return 1 if bad else 0
    if not args.out:
        DATA.mkdir(parents=True, exist_ok=True)
        for name, make in DATA_FILES.items():
            (DATA / name).write_text(dump(make()), encoding="utf-8", newline="\n")
    out.mkdir(parents=True, exist_ok=True)
    for name, data in made.items():
        (out / name).write_text(dump(data), encoding="utf-8", newline="\n")
        print("作りました:", out / name)
    return 0


if __name__ == "__main__":
    sys.exit(main())
