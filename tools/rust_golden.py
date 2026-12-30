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
import json
import logging
import os
import random
import sys
import tempfile
from pathlib import Path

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
    uris = [[str(p), s.to_uri(Path(p))] for p in ("/tmp/a b/梱包.sqlite3", "/x/%25/y#?.db")]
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


GOLDENS = {
    "土1_読み替え.json": golden_import_values,
    "土2_取り込み元.json": golden_sources,
    "土2_選び方.json": golden_pick,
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
        for name in bad:
            print("見本と Python の答えが違います:", name)
        return 1 if bad else 0
    out.mkdir(parents=True, exist_ok=True)
    for name, data in made.items():
        (out / name).write_text(dump(data), encoding="utf-8", newline="\n")
        print("作りました:", out / name)
    return 0


if __name__ == "__main__":
    sys.exit(main())
