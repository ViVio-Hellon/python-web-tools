#!/usr/bin/env python3
"""Access の読み方 2つ(Python の pyodbc + ACE と、Rust の cscript → ADODB → ACE)を並べる(Windows だけ。配らない)

    python tools/access_compare.py --bin src-tauri/target/release/pt_access.exe

試験用の Access ファイルをその場で作る(実データは使わない)。型ごとの端の値・空・改行・日本語・表の名前の記号を入れ、
出来上がりの sqlite3 の表・列・値・値の型が同じかを見る。
"""
from __future__ import annotations

import argparse
import datetime as dt
import decimal
import random
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "vendor" / "accdb_converter"))

CREATE = '''
Set c = CreateObject("ADOX.Catalog")
For Each p In Array("16.0", "12.0")
    On Error Resume Next
    c.Create "Provider=Microsoft.ACE.OLEDB." & p & ";Data Source=" & WScript.Arguments(0) & ";Jet OLEDB:Engine Type=" & WScript.Arguments(1)
    If Err.Number = 0 Then
        On Error GoTo 0
        c.ActiveConnection.Execute "CREATE TABLE [型ぜんぶ] ([番号] COUNTER PRIMARY KEY, [小] BYTE, [短] SHORT, [長] LONG, [単] SINGLE, [倍] DOUBLE, [金] CURRENCY, [数] DECIMAL(18,4), [日] DATETIME, [可] YESNO, [字] TEXT(255), [長文] MEMO, [塊] IMAGE, [印] GUID)"
        c.ActiveConnection.Execute "CREATE TABLE [空の表] ([列 1] TEXT(50), [a-b] LONG)"
        c.ActiveConnection.Execute "CREATE TABLE [記号 #1 (控え)] ([サイズ/幅] DOUBLE, [名前'x] TEXT(20))"
        c.ActiveConnection.Close
        WScript.Quit 0
    End If
    WScript.StdErr.WriteLine Hex(Err.Number)
    Err.Clear
Next
WScript.Quit 1
'''


def literal(v: object) -> str:
    """ODBC の Access は渡せない型があるので、文字と小数のほかは SQL に書く"""
    if type(v) in (str, float):
        return "?"
    if isinstance(v, bytes):
        return "0x" + v.hex()
    return f"#{v:%Y-%m-%d %H:%M:%S}#" if isinstance(v, dt.datetime) else f"'{v}'" if isinstance(v, decimal.Decimal) else str(int(v))


def make(path: Path, engine: int, work: Path) -> None:
    import pyodbc
    vbs = work / "create.vbs"
    vbs.write_text(CREATE, encoding="utf-16")                                              # DECIMAL は ADODB からだけ作れる
    subprocess.run(["cscript", "//nologo", str(vbs), str(path), str(engine)], check=True, timeout=120)
    conn = pyodbc.connect(r"DRIVER={Microsoft Access Driver (*.mdb, *.accdb)};DBQ=%s;" % path, autocommit=True)
    cur = conn.cursor()
    rnd = random.Random(7)
    texts = [None, "", " ", "あいう①㈱髙", "a\tb\r\nc\\n", "x" * 255, "'\"[]", "😀", "0012", "1E5"]
    nums = [None, 0.0, 0.1, 1 / 3, -2.5, 1e-300, 1.7976931348623157e308, 123456789.123456789, 5e-324, 2.0 ** 53 + 1, 1524.0000000000002]
    for i in range(1200):
        row = zip("小 短 長 単 倍 金 数 日 可 字 長文 塊 印".split(), (
                    rnd.choice([None, 0, 255]), rnd.choice([None, -32768, 32767, 5]), rnd.choice([None, -2147483648, 2147483647, 7]),
                    rnd.choice([None, 0.1, 1e10, -3.25, 1.17549435e-38]), nums[i] if i < len(nums) else rnd.uniform(-1e6, 1e6) * 10 ** rnd.randint(-12, 12),
                    rnd.choice([None, decimal.Decimal("12345.6789"), decimal.Decimal("-0.01")]), rnd.choice([None, decimal.Decimal("99999999999999.1234"), decimal.Decimal("-1.5")]),
                    rnd.choice([None, dt.datetime(2026, 12, 31, 23, 59, 59), dt.datetime(1899, 12, 30, 7, 8, 9), dt.datetime(1999, 1, 2), dt.datetime(2027, 1, 1, rnd.randrange(24), rnd.randrange(60), rnd.randrange(60))]),
                    rnd.random() < .5, texts[i % len(texts)], rnd.choice([None, "長い" * 3000, "行1\n行2"]), rnd.choice([None, bytes(range(256)) * 3, b"\x00"]),
                    rnd.choice([None, "{0F8FAD5B-D9CB-469F-A165-70867728950E}"])))
        row = {k: v for k, v in row if v is not None}                                            # 空の列は書かない(ODBC は空の型を決められない)
        cur.execute(f"INSERT INTO [型ぜんぶ] ({', '.join(f'[{k}]' for k in row)}) VALUES ({', '.join(map(literal, row.values()))})", *(v for v in row.values() if type(v) in (str, float)))
        if i < 30:
            cur.execute("INSERT INTO [記号 #1 (控え)] VALUES (?, ?)", i / 7, f"名{i}")
    conn.close()


def read(path: Path) -> dict:
    conn = sqlite3.connect(path)
    names = [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")]
    out = {}
    for n in names:
        q = '"' + n.replace('"', '""') + '"'
        out[n] = ([c[1:3] for c in conn.execute(f"PRAGMA table_info({q})")], sorted(map(repr, conn.execute(f"SELECT * FROM {q}"))))
    conn.close()
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", help="pt_access(省くと、Python で読んだ答えを残すだけ)")
    ap.add_argument("--save", type=Path, help="試験用の Access と、Python で読んだ答え(sqlite3)をここに残す(Python なしの版の試験が使う)")
    args = ap.parse_args()
    import engine
    import writers
    bad = 0
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
        work = Path(tmp) / "置き場所 1"
        work.mkdir()
        for name, kind in (("試し.accdb", 6), ("古い形.mdb", 5)):
            src = work / name
            make(src, kind, work)
            before = src.read_bytes()
            tables, desc = engine.read_source(str(src), prefer="pyodbc")
            writers.write_sqlite(tables, str(work / "py.sqlite3"))
            if args.save:
                args.save.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src, args.save / name)
                shutil.copy2(work / "py.sqlite3", args.save / f"{name}.sqlite3")
            if not args.bin:
                print(f"残しました: {name} 表 {len(tables)}")
                continue
            done = subprocess.run([args.bin, str(src), str(work / "rs.sqlite3")], capture_output=True, timeout=600)
            said = (done.stdout + done.stderr).decode("utf-8", "replace").strip()
            if done.returncode:
                print(f"[NG] {name}: 読めません {said}")
                bad += 1
                continue
            a, b = read(work / "py.sqlite3"), read(work / "rs.sqlite3")
            rows = sum(len(t[1]) for t in a.values())
            print(f"{name}: {desc} / {said} … 表 {len(a)} 行 {rows}")
            for t in sorted(set(a) | set(b)):
                if a.get(t) != b.get(t):
                    bad += 1
                    print(f"[NG] {name} の {t} が違う")
                    if t in a and t in b:
                        print("  列", a[t][0], b[t][0])
                        for x, y in [(x, y) for x, y in zip(a[t][1], b[t][1]) if x != y][:3]:
                            k = next((i for i, (p, q) in enumerate(zip(x, y)) if p != q), 0)
                            print("  Python", x[max(0, k - 60):k + 80], "\n  Rust  ", y[max(0, k - 60):k + 80])
            if src.read_bytes() != before:
                bad += 1
                print(f"[NG] {name} が書き換わった")
        # Access でないファイル・無いファイルは、理由を言って断る
        for name, body in () if not args.bin else (("壊れ.accdb", b"\x00\x01\x00\x00Standard ACE DB\x00" + b"x" * 5000), ("無い.accdb", None)):
            if body:
                (work / name).write_bytes(body)
            done = subprocess.run([args.bin, str(work / name), str(work / "no.sqlite3")], capture_output=True, timeout=600)
            said = done.stderr.decode("utf-8", "replace").strip()
            ok = done.returncode == 1 and "詳しく: " in said and said.split("詳しく: ")[1]
            print(("[OK]" if ok else "[NG]"), name, said[:300])
            bad += not ok
    print("結果: OK" if not bad else f"結果: NG ({bad})")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
