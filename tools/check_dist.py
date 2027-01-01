#!/usr/bin/env python3
"""配る一式(zip か、展開したフォルダ)の中身がそろっているか(配らない・GitHub Actions 用)

    python tools/check_dist.py --exe <exe> <zip か フォルダ>

`scripts/make_dist.py` が作ったものを、リポジトリと1ファイルずつ比べる。欠けている・大きさが違う・余分なものがあれば 1 で終わる。
"""
from __future__ import annotations

import argparse
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
import make_dist  # noqa: E402

# 名前で決め打ちにするもの(リポジトリや INCLUDE から消えていたら気づけるように)
MUST = ("梱包資材総合ツール.exe", "配布メモ.txt", "bridge.py", "start_app.py", "requirements.txt", "app/__init__.py", "app/templates/selection.html", "app/static/js/nav.js",
        "config/app.json", "config/places.json", "packaging_tool/schema.sql", "vendor/accdb_converter/engine.py", "Start.vbs", "start.bat", "stop.bat", "launcher_check.bat", "launcher_stop.bat")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("made", type=Path)
    ap.add_argument("--exe", type=Path, required=True)
    a = ap.parse_args()
    top = make_dist.INNER_FOLDER_NAME
    want = {f"{top}/{make_dist.EXE_NAME}": a.exe.stat().st_size}
    for name in make_dist.INCLUDE:
        for f in [ROOT / name] if (ROOT / name).is_file() else (ROOT / name).rglob("*"):
            if f.is_file() and not any(make_dist._excluded(p) for p in f.relative_to(ROOT).parts):
                want[f"{top}/{f.relative_to(ROOT).as_posix()}"] = f.stat().st_size
    if a.made.is_dir():
        have = {f.relative_to(a.made).as_posix(): f.stat().st_size for f in a.made.rglob("*") if f.is_file()}
    else:
        with zipfile.ZipFile(a.made) as z:
            bad_file = z.testzip()
            have = {i.filename: i.file_size for i in z.infolist() if not i.is_dir()}
        if bad_file:
            print("壊れている:", bad_file)
            return 1
    bad = [f"欠けている: {k}" for k in want if k not in have] + [f"大きさが違う: {k}" for k in want if k in have and have[k] != want[k]]
    bad += [f"欠けている: {m}" for m in MUST if f"{top}/{m}" not in have]
    bad += [f"余分: {k}" for k in have if k not in want and k != f"{top}/配布メモ.txt"]
    print("\n".join(bad[:50]))
    print(f"結果: NG({len(bad)})" if bad else f"結果: OK({len(have)} ファイル)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
