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
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))
sys.path.insert(0, str(ROOT))
from memo_loss_check import start  # noqa: E402

STAMP = re.compile(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}")


def steps_for(part: str) -> list[tuple[str, str, str | None, str | None]]:
    if part == "業10":
        import rust_golden
        # 日時を進められないので、30日たって消える場面は除く(見本との照合で確かめている)
        return [(m, p, b, c) for (m, p, b, c, _now) in rust_golden.MEMO_STEPS]
    raise SystemExit(f"知らない区切り: {part}")


def tables_for(part: str) -> list[str]:
    return {"業10": ["メモシート", "メモセル"]}[part]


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
            return r.status, r.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8")


def dump(db: Path, tables: list[str]) -> dict:
    conn = sqlite3.connect(str(db))
    try:
        return {t: [[STAMP.sub("<日時>", v) if isinstance(v, str) else v for v in row]
                    for row in conn.execute(f'SELECT * FROM "{t}" ORDER BY rowid')] for t in tables}
    finally:
        conn.close()


def run(exe: Path, part: str, python: bool) -> dict:
    local = Path(tempfile.mkdtemp(prefix=f"pt_part_{'py' if python else 'rs'}_"))
    (local / "data").mkdir(parents=True)
    (local / "data" / "user_config.json").write_text(json.dumps({"auto_import_on_start": False}), encoding="utf-8")
    if python:
        (local / "data" / "rust_off.txt").write_text(part + "\n", encoding="utf-8")
    env = dict(os.environ, PACKAGING_TOOL_LOCAL_DIR=str(local), PACKAGING_TOOL_QUIET="1")
    env.pop("PACKAGING_TOOL_DB_PATH", None)
    proc, ready = start(exe, env)
    answers = []
    try:
        for method, path, body, ctype in steps_for(part):
            status, text = send(ready["url"], method, path, body, ctype)
            answers.append([method, path, status, STAMP.sub("<日時>", text) if status != 500 else "(500)"])
    finally:
        subprocess.run([str(exe), "--stop", "--force"], env=env, capture_output=True, timeout=60)
        proc.wait(timeout=60)
    logs = "\n".join(p.read_text(encoding="utf-8", errors="replace") for p in (local / "logs").rglob("*.log")) if (local / "logs").exists() else ""
    return {"answers": answers, "db": dump(local / "data" / "packaging_tool.db", tables_for(part)),
            "gate_lines": logs.count("Rust が答えます")}


def main(argv=None) -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", required=True)
    ap.add_argument("--part", required=True)
    args = ap.parse_args(argv)
    exe = Path(args.exe).resolve()
    rs, py = run(exe, args.part, False), run(exe, args.part, True)
    bad = 0
    for a, b in zip(rs["answers"], py["answers"]):
        if a != b:
            bad += 1
            print(f"[NG] {a[0]} {a[1]}: Rust {a[2]} {a[3][:300]} / Python {b[2]} {b[3][:300]}")
    if len(rs["answers"]) != len(py["answers"]):
        bad += 1
        print("[NG] 答えの数が違う")
    if rs["db"] != py["db"]:
        bad += 1
        print("[NG] 終わったあとの手元DB が違う")
    print(f"[{'OK' if rs['gate_lines'] else 'NG'}] Rust で答えた側は、Python で確かめを通している(記録 {rs['gate_lines']} 行)")
    print(f"[{'OK' if not py['gate_lines'] else 'NG'}] Python に戻した側は、Python がそのまま答えている(記録 {py['gate_lines']} 行)")
    bad += (not rs["gate_lines"]) + bool(py["gate_lines"])
    print(f"{args.part}: 要求 {len(rs['answers'])} 件", "結果: OK" if not bad else f"結果: NG ({bad})")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
