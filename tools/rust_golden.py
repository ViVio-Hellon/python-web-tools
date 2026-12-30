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


GOLDENS = {
    "土1_読み替え.json": golden_import_values,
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
