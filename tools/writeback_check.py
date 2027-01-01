#!/usr/bin/env python3
"""共有DBへの書き込みの守り(土6)を、Python 版と Rust 版で並べて確かめる(配らない)

    python tools/writeback_check.py --bin src-tauri/target/debug/pt-writeback

**試験用の共有DB**(一時フォルダに作る)だけを使う。本物の共有・手元DB には触らない。

確かめること(Python 版と Rust 版で、送ったあとの共有DB・手元の同期記録が1文字も違わないか):

  1. ふつうに送る             … 発注・入出庫(在庫の増減)・コメント・ボード使用実績・印(確認済み・取り消し・外した印)
  2. 途中で通信が切れる       … 送ったあと手元に「済」と書く前に落ちる → 10分たって同じ送信IDで送り直す → 二重にならない
                                 共有が見えない間に送る → 送らずに理由だけ返す → 見えたら送る
  3. 同じ物を2回送る           … 続けて2回送る / 手元の記録が欠けて全部送り直す / 2台が同じ発注キーの行を持つ
  4. 2台が同時に書く           … Python 同士・Rust 同士・Python と Rust を同時に動かし、全部が1回ずつ届く・番号が重ならない・
                                 在庫が両方の分だけ増える

    python tools/writeback_check.py send --local <手元DB> --shared <共有DB> [--ids <ファイル>] [--crash-after N] [--loops N]
        Python 版で送る(Rust 版の pt-writeback と同じ引数・同じ形の答え)
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORK = Path(tempfile.mkdtemp(prefix="pt-wb-"))
os.environ.setdefault("PACKAGING_TOOL_LOCAL_DIR", str(WORK / "local"))
os.environ.setdefault("PACKAGING_TOOL_LOG_DIR", str(WORK / "log"))
os.environ.setdefault("PACKAGING_TOOL_CONFIG_PATH", str(WORK / "user_config.json"))
os.environ.setdefault("PACKAGING_TOOL_DB_PATH", str(WORK / "local.db"))
sys.path.insert(0, str(ROOT))


# ------------------------------------------------------------------ Python 版で送る
def py_send(local: Path, shared: Path, ids: list[str], crash_after: int | None, loops: int) -> dict:
    import logging
    logging.disable(logging.CRITICAL)
    from packaging_tool import db, outbox_sync, sync_writeback
    db.now_db_string = lambda: "2026-12-30 10:00:00"      # pt-writeback の --now と同じ

    queue = list(ids)

    class FakeUuid:
        def __init__(self, h):
            self.hex = h

    real_uuid4 = outbox_sync.uuid.uuid4
    outbox_sync.uuid.uuid4 = lambda: FakeUuid(queue.pop(0)) if queue else real_uuid4()
    total = {"sent": 0, "marked": 0, "errors": [], "skipped": "", "crashed": False}
    conn = db.get_connection(local)
    real_mark = outbox_sync.mark_synced
    for _ in range(loops):
        count = [0]

        def mark(conn_, spec, row_ids):
            count[0] += 1
            if crash_after is not None and count[0] == crash_after:
                raise RuntimeError("ここで落ちた(試験)")
            return real_mark(conn_, spec, row_ids)
        outbox_sync.mark_synced = mark
        try:
            r = sync_writeback._write_back(conn, shared)
            if r.skipped_reason:
                total["skipped"] = r.skipped_reason
            total["sent"] += r.total
            total["marked"] += r.total_marked
            total["errors"] += r.errors
        except RuntimeError as exc:
            total["crashed"] = True
            total["errors"].append(str(exc))
            break
        finally:
            outbox_sync.mark_synced = real_mark
    conn.close()
    return total


# ------------------------------------------------------------------ 試験の材料
SHARED_SQL = [
    # Access から変換した共有の表(型の無い列。番号は振られない)。送信端末などの列はまだ無い(足しに行く)
    'CREATE TABLE "資材パレット注文管理" ("管理番号", "登録日時", "LotNo", "品名", "発注コード", "単位", "材質", "調質", "厚", "幅", "丈",'
    ' "用途コード", "納入先", "発注数", "取り消し済", "取り消し日時", "確認済み", "確認日時")',
    'INSERT INTO "資材パレット注文管理" VALUES (1, \'2026-12-01 08:00:00\', \'L0001\', \'松板\', \'C1\', \'枚\', \'\', \'\', 1.5, 900, 1800, \'\', \'\', 2, NULL, NULL, NULL, NULL)',
    'CREATE TABLE "パレット入出庫履歴" ("管理番号", "幅", "丈", "業界", "記号", "位置", "区分", "数量", "在庫数_更新後", "更新日時", "備考")',
    'CREATE TABLE "PalletMaster" ("管理番号", "幅", "丈", "巾適合min", "巾適合max", "丈適合min", "丈適合max", "業界", "記号", "位置", "在庫数",'
    ' "リスト管理", "桁数", "脚数", "コード", "単位", "備考", "更新日時")',
    'INSERT INTO "PalletMaster" VALUES (\'7\', \'1100\', \'1100\', 0, 0, 0, 0, \'一般\', \'\', \'A-1\', \'5\', \'\', 0, 0, \'\', \'\', \'\', \'x\')',
    'INSERT INTO "PalletMaster" VALUES (\'8\', \'1200\', \'1000\', 0, 0, 0, 0, \'一般\', \'\', \'B-2\', \'3\', \'要\', 0, 0, \'\', \'\', \'\', \'x\')',
]


def make_shared(path: Path) -> None:
    conn = sqlite3.connect(str(path))
    for sql in SHARED_SQL:
        conn.execute(sql)
    conn.commit()
    conn.close()


def make_local(path: Path, tag: str, n: int = 3, *, same_keys: bool = False) -> None:
    """手元DB(この端末で作った行)。`tag` は端末の印(発注キー・コメントIDを端末ごとに変える)"""
    from packaging_tool import db
    conn = db.get_connection(path)
    db.apply_schema(conn)
    key = "共通" if same_keys else tag
    for i in range(n):
        conn.execute('INSERT INTO "資材パレット注文管理" (登録日時, LotNo, 品名, 発注コード, 単位, 厚, 幅, 丈, 発注数, 送信端末, 発注キー)'
                     " VALUES (?, ?, '松板', 'C1', '枚', 1.5, 900, 1800, 1, ?, ?)",
                     (f"2026-12-30 09:0{i}:00", f"L{tag}{i}", tag, f"K-{key}-{i}"))
        conn.execute('INSERT INTO "発注コメント" (発注キー, コメントID, 書いた端末, 書いた側, 本文, 書いた日時)'
                     " VALUES (?, ?, ?, '現場', ?, '2026-12-30 09:10:00')", (f"K-{key}-{i}", f"C-{key}-{i}", tag, f"本文{i}"))
        conn.execute('INSERT INTO "パレット入出庫履歴" (幅, 丈, 位置, 区分, 数量, 在庫数_更新後, 更新日時) VALUES (1100, 1100, \'A-1\', \'受入\', 2, 0, ?)',
                     (f"2026-12-30 09:2{i}:00",))
    conn.execute('INSERT INTO "パレット入出庫履歴" (幅, 丈, 位置, 区分, 数量, 在庫数_更新後, 更新日時) VALUES (1300, 1300, \'C-3\', \'受入\', 4, 4, \'2026-12-30 09:30:00\')')
    conn.execute('INSERT INTO "パレット入出庫履歴" (幅, 丈, 位置, 区分, 数量, 在庫数_更新後, 更新日時) VALUES (1200, 1000, \'B-2\', \'払出\', 3, 0, \'2026-12-30 09:31:00\')')
    conn.execute('INSERT INTO "パレット入出庫履歴" (幅, 丈, 位置, 区分, 数量, 在庫数_更新後, 更新日時) VALUES (9, 9, \'無い\', \'払出\', 1, 0, \'2026-12-30 09:32:00\')')
    conn.execute('INSERT INTO "ボード使用実績" (ボード幅, ボード丈, ボードタイプ, 枚数, 使用日時) VALUES (900, 1800, \'A\', 2, \'2026-12-30 09:40:00\')')
    # 取り込んだ行(送らない)と、共有の1行目を取り込んで印を付けた行
    conn.execute('INSERT INTO "資材パレット注文管理" (登録日時, LotNo, 品名, 発注コード, 単位, 厚, 幅, 丈, 作成元) VALUES (\'x\', \'取込\', \'x\', \'x\', \'x\', 1, 1, 1, \'取込\')')
    conn.execute('INSERT INTO "資材パレット注文管理" (登録日時, LotNo, 品名, 発注コード, 単位, 厚, 幅, 丈, 取込元管理番号, 確認済み, 確認日時, 印未反映, 作成元)'
                 " VALUES ('2026-12-01 08:00:00', 'L0001', '松板', 'C1', '枚', 1.5, 900, 1800, 1, '確認', '2026-12-30 09:50:00', '1', '取込')")
    # 実績(控え): 新しい2件(同じ中身の写しを含む3件目は、中身が同じなので共有では1件になる)・消した1件
    for i, lot in enumerate((f"L{key}0", f"L{key}1", f"L{key}1")):
        cur = conn.execute('INSERT INTO "パレット実績ヘッダ" (保存形式, パレット幅, パレット丈, 製品幅, LotNo, 登録日時, 使用回数, 使用回数未反映)'
                           " VALUES (2, 1100, 1100, 900, ?, ?, 1, 0)", (lot, f"2026/12/30 0{min(i, 1)}:00:00"))
        for n in range(3):
            conn.execute('INSERT INTO "パレット実績選定" (実績ID, 区分, 行順, 幅, 丈, 枚数) VALUES (?, \'上\', ?, 900, 300, ?)', (cur.lastrowid, n, n + 1))
            conn.execute('INSERT INTO "パレット実績カット" (実績ID, 種別, キー, 値) VALUES (?, \'幅\', ?, 5)', (cur.lastrowid, f"k{n}"))
        conn.execute('INSERT INTO "パレット実績配置" (実績ID, 区分, 順番, 座標X) VALUES (?, \'上\', 1, 0)', (cur.lastrowid,))
    conn.execute('INSERT INTO "実績削除待ち" VALUES (77, \'\', \'x\')')
    conn.commit()
    conn.close()


def dump_shared(path: Path) -> dict:
    conn = sqlite3.connect(str(path))
    out = {}
    for (name,) in conn.execute("SELECT name FROM sqlite_master WHERE type IN ('table','index') AND name NOT LIKE 'sqlite_%' ORDER BY name"):
        sql = conn.execute("SELECT sql FROM sqlite_master WHERE name = ?", (name,)).fetchone()[0]
        item = {"sql": sql}
        if sql and sql.upper().startswith("CREATE TABLE"):
            item["rows"] = [list(r) for r in conn.execute(f'SELECT * FROM "{name}" ORDER BY rowid')]
        out[name] = item
    conn.close()
    return out


def dump_local(path: Path) -> dict:
    conn = sqlite3.connect(str(path))
    have = conn.execute("SELECT 1 FROM sqlite_master WHERE name = 'Access同期記録'").fetchone()
    log = [list(r) for r in conn.execute('SELECT テーブル名, 行ID, 送信ID, 状態 FROM "Access同期記録" ORDER BY テーブル名, 行ID')] if have else []
    marks = [list(r) for r in conn.execute('SELECT 管理番号, 印未反映 FROM "資材パレット注文管理" ORDER BY 管理番号')]
    pats = [list(r) for r in conn.execute('SELECT 実績ID, 取込元実績ID, 送信ID, 使用回数, 使用回数未反映 FROM "パレット実績ヘッダ" ORDER BY 実績ID')]
    gone = [list(r) for r in conn.execute('SELECT * FROM "実績削除待ち"')]
    conn.close()
    return {"sync_log": log, "marks": marks, "patterns": pats, "deleted": gone}


def ids_file(prefix: str, n: int = 200) -> Path:
    p = WORK / f"ids_{prefix}.txt"
    p.write_text("\n".join(f"{prefix}{i:030x}" for i in range(n)), encoding="utf-8")
    return p


def run(engine: str, bin_: str, local: Path, shared: Path, ids: Path, *extra: str) -> dict:
    if engine == "rust":
        cmd = [bin_, "--local", str(local), "--shared", str(shared), "--ids", str(ids), *extra]
    else:
        cmd = [sys.executable, str(Path(__file__).resolve()), "send", "--local", str(local), "--shared", str(shared), "--ids", str(ids), *extra]
    done = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", timeout=600,
                          env=dict(os.environ, PYTHONIOENCODING="utf-8"))
    line = [x for x in done.stdout.splitlines() if x.startswith("{")]
    if not line:
        raise SystemExit(f"{engine} が答えませんでした: {done.stdout}\n{done.stderr}")
    return json.loads(line[-1])


def age_claims(local: Path, minutes: int = 11) -> None:
    """「送信中」の予約を minutes 分前のことにする(時間がたったのと同じ)"""
    conn = sqlite3.connect(str(local))
    conn.execute('UPDATE "Access同期記録" SET 同期日時 = datetime(\'now\', \'localtime\', ?) WHERE 状態 = \'送信中\'', (f"-{minutes} minutes",))
    conn.commit()
    conn.close()


# ------------------------------------------------------------------ 場面
results: list = []


def check(label: str, ok: bool, detail: str = "") -> None:
    results.append(ok)
    print(("[OK] " if ok else "[NG] ") + label + (f"  {detail}" if detail and not ok else ""), flush=True)


def side_by_side(label: str, bin_: str, steps) -> tuple[dict, dict]:
    """同じ材料を2つ作り、Python 版と Rust 版で同じ手順を流して、共有と手元を比べる"""
    outs = {}
    for engine in ("python", "rust"):
        d = WORK / f"{label}_{engine}"
        d.mkdir()
        shared, local = d / "共有.sqlite3", d / "手元.db"
        make_shared(shared)
        make_local(local, "A")
        answers = steps(engine, d, shared, local)
        outs[engine] = {"answers": answers, "shared": dump_shared(shared), "local": dump_local(local)}
    py, rs = outs["python"], outs["rust"]
    for part in ("answers", "shared", "local"):
        same = py[part] == rs[part]
        check(f"{label}: {part} が Python 版と同じ", same,
              "" if same else json.dumps({"python": py[part], "rust": rs[part]}, ensure_ascii=False)[:3000])
    return py, rs


def scenario_normal(bin_: str) -> None:
    def steps(engine, d, shared, local):
        a = run(engine, bin_, local, shared, ids_file("a"))
        # 印: 確認済みを付ける・取り消す・外す(手元で付けて、もう一度送る)
        conn = sqlite3.connect(str(local))
        conn.execute('UPDATE "資材パレット注文管理" SET 確認済み = \'確認\', 確認日時 = \'2026-12-30 11:00:00\', 印未反映 = \'1\' WHERE LotNo = \'LA0\'')
        conn.execute('UPDATE "資材パレット注文管理" SET 取り消し済 = \'取消\', 取り消し日時 = \'2026-12-30 11:01:00\', 印未反映 = \'1\' WHERE LotNo = \'LA1\'')
        conn.commit()
        conn.close()
        b = run(engine, bin_, local, shared, ids_file("b"))
        conn = sqlite3.connect(str(local))
        conn.execute('UPDATE "資材パレット注文管理" SET 確認済み = NULL, 確認日時 = NULL, 印未反映 = \'外す:2026-12-30 11:00:00\' WHERE LotNo = \'LA0\'')
        conn.execute('UPDATE "資材パレット注文管理" SET 確認済み = \'確認\', 確認日時 = \'2026-12-30 11:02:00\', 印未反映 = \'1\' WHERE LotNo = \'LA1\'')
        conn.commit()
        conn.close()
        # 実績: 読んだ回数を足す・1件を消す
        conn = sqlite3.connect(str(local))
        conn.execute('UPDATE "パレット実績ヘッダ" SET 使用回数未反映 = 3 WHERE 実績ID = 1')
        conn.execute('INSERT INTO "実績削除待ち" SELECT 取込元実績ID, 送信ID, 登録日時 FROM "パレット実績ヘッダ" WHERE 実績ID = 2')
        conn.execute('DELETE FROM "パレット実績ヘッダ" WHERE 実績ID = 2')
        conn.commit()
        conn.close()
        c = run(engine, bin_, local, shared, ids_file("c"))
        return [a, b, c]
    py, _ = side_by_side("1 ふつうに送る", bin_, steps)
    rows = py["shared"]["資材パレット注文管理"]["rows"]
    check("1: 発注は手元の3行が1回ずつ届く(取り込んだ行は送らない)", len(rows) == 4, str(len(rows)))
    pats = py["shared"]["パレット実績ヘッダ"]["rows"]
    check("1: 実績は写しを足さず、読んだ回数を足し、消した1件は消える(残り1件・回数4)", len(pats) == 1 and pats[0][18] == 4, str(pats))
    stock = {(r[1], r[2], r[9]): r[10] for r in py["shared"]["PalletMaster"]["rows"]}
    check("1: 在庫は増減で動く(受入 2×3 → 5+6=11、新しい置き場 4、払出で0になったリスト管理「要」の行は残る)",
          stock.get(("1100", "1100", "A-1")) in (11, "11") and stock.get((1300, 1300, "C-3")) == 4 and stock.get(("1200", "1000", "B-2")) in (0, "0"), str(stock))


def scenario_guards(bin_: str) -> None:
    """二重登録の防止を用意したときの1行ずつ(表・索引のあるもの・無いもの・重複が残っているもの)"""
    def steps(engine, d, shared, local):
        conn = sqlite3.connect(str(shared))
        conn.execute('CREATE TABLE "発注コメント" ("管理番号", "発注キー", "コメントID", "本文", "送信ID")')
        conn.executemany('INSERT INTO "発注コメント" VALUES (?, \'K\', ?, \'x\', ?)', [(1, "C1", ""), (2, "C1", ""), (3, "", "z")])
        conn.execute('CREATE TABLE "パレット実績ヘッダ" ("実績ID", "LotNo")')
        conn.commit()
        conn.close()
        if engine == "rust":
            done = subprocess.run([bin_, "--guards", "--local", str(local), "--shared", str(shared)], capture_output=True, text=True, encoding="utf-8", timeout=60)
            return json.loads(done.stdout.splitlines()[-1])
        import logging
        logging.disable(logging.CRITICAL)
        from packaging_tool import sync_writeback
        lines = sync_writeback.ensure_guards(shared)
        logging.disable(logging.NOTSET)
        return lines
    py, _ = side_by_side("5 守りを用意する", bin_, steps)
    check("5: 重複が残る表は、付けられない理由を言う", any("2組" in x or "1組" in x for x in py["answers"]), str(py["answers"]))


def scenario_cut(bin_: str) -> None:
    def steps(engine, d, shared, local):
        a = run(engine, bin_, local, shared, ids_file("a"), "--crash-after", "2")
        b = run(engine, bin_, local, shared, ids_file("b"))
        age_claims(local)
        c = run(engine, bin_, local, shared, ids_file("c"))
        hidden = shared.with_name("共有_見えない.sqlite3")
        conn = sqlite3.connect(str(local))
        conn.execute('INSERT INTO "発注コメント" (発注キー, コメントID, 書いた端末, 書いた側, 本文, 書いた日時) VALUES (\'K\', \'C-後\', \'A\', \'現場\', \'あと\', \'x\')')
        conn.commit()
        conn.close()
        shared.rename(hidden)
        e = run(engine, bin_, local, shared, ids_file("e"))
        hidden.rename(shared)
        f = run(engine, bin_, local, shared, ids_file("f"))
        return [a, b, c, {"skipped": bool(e["skipped"]), "sent": e["sent"]}, f]
    py, _ = side_by_side("2 途中で通信が切れる", bin_, steps)
    rows = py["shared"]["資材パレット注文管理"]["rows"]
    check("2: 落ちたあとも二重にならない(発注 4行)", len(rows) == 4, str(len(rows)))
    comments = py["shared"]["発注コメント"]["rows"]
    check("2: 共有が見えない間の分は、見えたら届く(コメント 4行)", len(comments) == 4, str(len(comments)))
    check("2: 手元に「送信中」が残っていない", not [r for r in py["local"]["sync_log"] if r[3] == "送信中"], str(py["local"]["sync_log"]))


def scenario_twice(bin_: str) -> None:
    def steps(engine, d, shared, local):
        a = run(engine, bin_, local, shared, ids_file("a"))
        b = run(engine, bin_, local, shared, ids_file("b"))
        conn = sqlite3.connect(str(local))
        conn.execute('DELETE FROM "Access同期記録"')      # 記録が欠けた
        conn.execute('UPDATE "パレット実績ヘッダ" SET 取込元実績ID = NULL, 送信ID = CASE 実績ID WHEN 1 THEN NULL ELSE 送信ID END')
        conn.commit()
        conn.close()
        c = run(engine, bin_, local, shared, ids_file("c"))
        other = d / "もう1台.db"
        make_local(other, "A")                            # 同じ発注キー・コメントIDを持つ2台目
        e = run(engine, bin_, other, shared, ids_file("e"))
        return [a, b, c, e]
    py, _ = side_by_side("3 同じ物を2回送る", bin_, steps)
    s = py["shared"]
    check("3: 発注は発注キーごとに1行(4行)", len(s["資材パレット注文管理"]["rows"]) == 4, str(len(s["資材パレット注文管理"]["rows"])))
    check("3: コメントはコメントIDごとに1行(3行)", len(s["発注コメント"]["rows"]) == 3, str(len(s["発注コメント"]["rows"])))
    check("3: 「同じ番号は1つだけ」の索引がある", "UX_資材パレット注文管理_固定番号" in s and "UX_発注コメント_固定番号" in s)


def scenario_together(bin_: str, a_engine: str, b_engine: str, n: int = 30) -> None:
    d = WORK / f"4_{a_engine}_{b_engine}"
    d.mkdir()
    shared = d / "共有.sqlite3"
    make_shared(shared)
    locals_ = []
    for tag, eng in (("A", a_engine), ("B", b_engine)):
        p = d / f"{tag}.db"
        make_local(p, tag, n)
        locals_.append((eng, p, tag))
    procs = []
    for eng, p, tag in locals_:
        if eng == "rust":
            cmd = [bin_, "--local", str(p), "--shared", str(shared), "--loops", "3"]
        else:
            cmd = [sys.executable, str(Path(__file__).resolve()), "send", "--local", str(p), "--shared", str(shared), "--loops", "3"]
        procs.append(subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8",
                                      env=dict(os.environ, PYTHONIOENCODING="utf-8")))
    answers = [json.loads([x for x in pr.communicate(timeout=900)[0].splitlines() if x.startswith("{")][-1]) for pr in procs]
    s = dump_shared(shared)
    orders = s["資材パレット注文管理"]["rows"]
    keys = [r[19] for r in orders if len(r) > 19 and r[19]]
    numbers = [int(r[0]) for r in orders]
    label = f"4 2台が同時に書く({a_engine}+{b_engine})"
    check(f"{label}: 発注が全部1回ずつ届く({2 * n}+1行)", len(orders) == 2 * n + 1 and len(set(keys)) == 2 * n, f"{len(orders)} {answers}")
    check(f"{label}: 番号(管理番号)が重ならない", len(set(numbers)) == len(numbers), str(sorted(numbers)))
    stock = {(str(r[1]), str(r[2]), r[9]): int(r[10]) for r in s["PalletMaster"]["rows"]}
    heads = s["パレット実績ヘッダ"]["rows"]
    check(f"{label}: 実績は中身の違う分だけ1回ずつ(4件)・明細も欠けない", len(heads) == 4 and len(s["パレット実績選定"]["rows"]) == 12
          and len({r[0] for r in heads}) == 4, str(heads))
    check(f"{label}: 在庫は両方の分だけ増える(5 + 2×{n}×2)", stock.get(("1100", "1100", "A-1")) == 5 + 2 * n * 2, str(stock))
    check(f"{label}: 送れなかった行が無い", not any(a["errors"] for a in answers), str(answers)[:800])


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("what", nargs="?", default="check")
    ap.add_argument("--bin")
    ap.add_argument("--local")
    ap.add_argument("--shared")
    ap.add_argument("--ids")
    ap.add_argument("--crash-after", type=int)
    ap.add_argument("--loops", type=int, default=1)
    args = ap.parse_args(argv)
    if args.what == "send":
        ids = Path(args.ids).read_text(encoding="utf-8").splitlines() if args.ids else []
        print(json.dumps(py_send(Path(args.local), Path(args.shared), ids, args.crash_after, args.loops), ensure_ascii=False))
        return 0
    bin_ = str(Path(args.bin).resolve())
    scenario_normal(bin_)
    scenario_guards(bin_)
    scenario_cut(bin_)
    scenario_twice(bin_)
    for a, b in (("python", "python"), ("rust", "rust"), ("python", "rust")):
        scenario_together(bin_, a, b)
    shutil.rmtree(WORK, ignore_errors=True)
    print("結果:", "OK" if all(results) else "NG", f"({sum(results)}/{len(results)})")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
