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
import time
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
    raise SystemExit(f"知らない区切り: {part}")


def tables_for(part: str) -> list[str]:
    return {"業10": ["メモシート", "メモセル"], "業9": []}[part]


def prepare(part: str, local: Path) -> dict:
    """区切りの準備(業9 は試験用の閲覧システムを立てて、取得先を設定に書く)。"""
    if part != "業9":
        return {"auto_import_on_start": False}
    global _SPEC
    if "_SPEC" not in globals():
        import rust_golden
        rust_golden.SPEC_MAX_BYTES = 20 * 1024 * 1024
        _SPEC = rust_golden.spec_server()
    return {"auto_import_on_start": False, "spec_sheet_url": f"http://127.0.0.1:{_SPEC.server_address[1]}/spec/{{no}}"}


def _closed_port() -> int:
    import socket
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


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
            return r.status, data.decode("utf-8") if "json" in kind else f"{kind} {r.headers.get('Content-Disposition', '')} {data.hex()}"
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
    (local / "data" / "user_config.json").write_text(json.dumps(prepare(part, local)), encoding="utf-8")
    if python:
        (local / "data" / "rust_off.txt").write_text(part + "\n", encoding="utf-8")
    env = dict(os.environ, PACKAGING_TOOL_LOCAL_DIR=str(local), PACKAGING_TOOL_QUIET="1")
    for name in ("PACKAGING_TOOL_DB_PATH", "PACKAGING_TOOL_CONFIG_PATH", "PACKAGING_TOOL_LOG_DIR"):
        env.pop(name, None)                        # 見本作り(rust_golden)の置き場所を exe に渡さない
    proc, ready = start(exe, env)
    answers = []
    try:
        for method, path, body, ctype in steps_for(part):
            if method == "SET":                       # 取得先を変える(業9)
                conf = json.loads((local / "data" / "user_config.json").read_text(encoding="utf-8"))
                conf["spec_sheet_url"] = {"refused": f"http://127.0.0.1:{CLOSED}/spec/{{no}}",
                                          "dns": "http://nohost.invalid/spec/{no}"}[path]
                (local / "data" / "user_config.json").write_text(json.dumps(conf), encoding="utf-8")
                continue
            if method == "WAIT":                      # 取り終わるまで聞き直す
                end = time.time() + 30
                while True:
                    status, text = send(ready["url"], "GET", path, None, None)
                    if '"state":"loading"' not in text or time.time() > end:
                        break
                    time.sleep(0.2)
            else:
                status, text = send(ready["url"], method, path, body, ctype)
            text = FETCHED.sub('"fetched_at":"<時刻>"', STAMP.sub("<日時>", text))
            answers.append([method, path, status, text if status != 500 else "(500)"])
    finally:
        subprocess.run([str(exe), "--stop", "--force"], env=env, capture_output=True, timeout=60)
        proc.wait(timeout=60)
    logs = "\n".join(p.read_text(encoding="utf-8", errors="replace") for p in (local / "logs").rglob("*.log")) if (local / "logs").exists() else ""
    cache = sorted(str(p.relative_to(local)) + ":" + str(p.stat().st_size) for p in (local / "cache").rglob("*.bin")) if (local / "cache").exists() else []
    return {"answers": answers, "db": dump(local / "data" / "packaging_tool.db", tables_for(part)) if tables_for(part) else cache,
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
