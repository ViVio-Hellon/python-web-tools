#!/usr/bin/env python3
"""前の版(Python で動く版)を本当に動かして使い、その PC のデータを残す(配らない・試験用)

    python tools/carry_data.py --app <前の版のフォルダ> --home C:\\pt_carry

Python なしの版が、前の版のデータをそのまま引き継げるかを確かめるための材料。`<home>` に次を作る:

    local\\           前の版が使っていた手元の置き場所(DB・設定・配置図・メモの控え)
    share\\           共有フォルダ役の試験用マスタ
    expected.json    引き継がれているはずのもの(表の行・設定・配置図・まだ送れていない発注とコメント)

画面と同じ要求(HTTP)で使う。最後に共有を見えなくして発注とコメントを書き、**送れていないまま**終わらせる。
"""
from __future__ import annotations

import argparse
import json
import os
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
SHARE = "梱包資材マスタ.sqlite3"


class Old:
    def __init__(self, app: Path, home: Path) -> None:
        self.home, self.local = home, home / "local"
        env = {k: v for k, v in os.environ.items() if not k.startswith("PACKAGING_TOOL_")}
        env.update(PACKAGING_TOOL_LOCAL_DIR=str(self.local), PACKAGING_TOOL_QUIET="1", PYTHONIOENCODING="utf-8")
        self.out = open(home / "old.log", "wb")
        self.proc = subprocess.Popen([sys.executable, str(app / "start_app.py"), "--no-browser"], env=env, cwd=str(app),
                                     stdin=subprocess.DEVNULL, stdout=self.out, stderr=subprocess.STDOUT)
        end = time.time() + 120
        while time.time() < end and self.proc.poll() is None:
            for f in (self.local / "runtime").glob("*.lock"):
                try:
                    v = json.loads(f.read_text("utf-8"))
                except (OSError, ValueError):
                    continue
                if v.get("port"):
                    self.url, self.token = f"http://127.0.0.1:{v['port']}", v.get("token", "")
                    if self.ask("GET", "/api/health", quiet=True)[1].get("ready"):
                        return
            time.sleep(0.3)
        raise SystemExit("前の版が起動しません:\n" + (home / "old.log").read_text("utf-8", "replace")[-3000:])

    def ask(self, method: str, path: str, body=None, *, quiet: bool = False) -> tuple[int, dict]:
        req = urllib.request.Request(self.url + path, method=method, data=None if body is None else json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json", "X-Tool-Token": self.token, "Origin": self.url})
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                status, data = r.status, r.read()
        except urllib.error.HTTPError as e:
            status, data = e.code, e.read()
        except OSError:
            status, data = 0, b""
        try:
            value = json.loads(data)
        except ValueError:
            value = {}
        if not quiet:
            print(f"  {status} {method} {path}", flush=True)
            if status != 200:
                raise SystemExit(f"前の版が {status} を返しました: {data.decode('utf-8', 'replace')[:500]}")
        return status, value

    def post(self, path: str, **body) -> dict:
        return self.ask("POST", path, body)[1]

    def rows(self, sql: str) -> list:
        conn = sqlite3.connect(str(self.local / "data" / "packaging_tool.db"), timeout=30)
        try:
            return conn.execute(sql).fetchall()
        finally:
            conn.close()

    def until(self, sql: str, what: str) -> None:
        end = time.time() + 90
        while not self.rows(sql):
            if time.time() > end:
                raise SystemExit(f"待ちきれません: {what}")
            self.ask("GET", "/api/health?beat=1", quiet=True)
            time.sleep(0.5)

    def stop(self) -> None:
        self.ask("POST", "/api/shutdown", {"force": True})
        self.proc.wait(timeout=60)
        self.out.close()


def dump(db: Path) -> dict:
    conn = sqlite3.connect(str(db))
    try:
        names = [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
        out = {}
        for n in names:
            cur = conn.execute(f'SELECT * FROM "{n}"')
            out[n] = {"columns": [c[0] for c in cur.description], "rows": [[v.hex() if isinstance(v, bytes) else v for v in r] for r in cur]}
        return out
    finally:
        conn.close()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--app", type=Path, required=True)
    ap.add_argument("--home", type=Path, required=True)
    a = ap.parse_args()
    home = a.home.resolve()
    home.mkdir(parents=True)
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
    import part_compare
    part_compare.make_share(home / "share")
    (home / "local" / "data").mkdir(parents=True)
    places = {k: str(home / "share") for k in ("master_db_dir", "kanban_db_dir", "threshold_db_dir", "lot_db_dir")}
    (home / "local" / "data" / "user_config.json").write_text(json.dumps({**places, "export_dir": str(home / "out")}, ensure_ascii=False), "utf-8")
    version = json.loads((a.app / "config" / "app.json").read_text("utf-8"))["version"]
    print(f"前の版 VER{version} を動かします")
    old = Old(a.app.resolve(), home)
    order = {"hatchu_code": "C1", "tani": "台", "atu": "1.5", "haba": "1100", "take": "1100", "hatchu_suu": "2"}
    old.post("/api/mode", mode="field")
    old.post("/api/warehouse/send", lot_no="K1", hinmei="木製パレット 1100x1100", comment="届いた発注", **order)
    old.until("SELECT 1 FROM 資材パレット注文管理 WHERE LotNo = 'K1'", "発注")
    # メモ・画面の覚え・配置図
    made = old.post("/api/memo/sheets", name="引き継ぎメモ")
    sheet = (made.get("sheet") or made)["id"]
    rev = old.ask("GET", f"/api/memo/sheets/{sheet}")[1]
    rev = (rev.get("sheet") or rev)["rev"]
    old.post(f"/api/memo/sheets/{sheet}/save", rev=rev, ops=[{"op": "cells", "cells": [{"r": 0, "c": 0, "v": "前の版で書いた字"}, {"r": 3, "c": 2, "v": "①㈱髙"}]}])
    old.post(f"/api/memo/sheets/{sheet}/backup", rev=rev + 1, ops=[{"op": "cells", "cells": [{"r": 1, "c": 0, "v": "届かなかった字"}]}], at=int(time.time() * 1000))
    old.post("/api/client-store", set={"pt.draft.carry": "打ちかけ", "x": "2"})
    old.post("/api/inventory/map/edit", on=True)
    old.post("/api/inventory/map/add", name="引き継ぎの棚")
    old.post("/api/inventory/map/save")
    old.post("/api/layout/edit", on=True)
    old.post("/api/layout/move", name="lblItem1", x=77, y=33)
    old.post("/api/layout/save")
    time.sleep(3)
    # 共有が見えないあいだに書く → 送れないまま終わる
    (home / "share").rename(home / "share_見えない")
    old.post("/api/warehouse/send", lot_no="K2", hinmei="松板", comment="まだ届いていない発注", **order)
    old.until("SELECT 1 FROM 資材パレット注文管理 WHERE LotNo = 'K2'", "送れていない発注")
    time.sleep(3)
    old.stop()
    (home / "share_見えない").rename(home / "share")
    share = dump(home / "share" / SHARE)
    at = share["資材パレット注文管理"]["columns"].index("LotNo")
    lots = [r[at] for r in share["資材パレット注文管理"]["rows"]]
    if "K1" not in lots or "K2" in lots:
        raise SystemExit(f"材料が思った形になっていません(共有の発注: {lots})")
    data = home / "local" / "data"
    expected = {"version": version, "sheet": sheet, "local": dump(data / "packaging_tool.db"), "config": json.loads((data / "user_config.json").read_text("utf-8-sig")),
                "files": {f.relative_to(home / "local").as_posix(): f.read_text("utf-8") for f in sorted(data.rglob("*.json")) if f.name != "user_config.json"}}
    (home / "expected.json").write_text(json.dumps(expected, ensure_ascii=False, indent=1), "utf-8")
    print(f"作りました: {home} 表 {len(expected['local'])} 行 {sum(len(t['rows']) for t in expected['local'].values())} ファイル {list(expected['files'])}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
