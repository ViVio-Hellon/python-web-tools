"""仕掛台帳の1つ目(第1パス)が続けて読めなかった回数(VER4.9.9)

現場の声:「第1パスが読めない時、すぐ第2パスに行くことは問題と考えている」→ 判断「3回続けて無ければ第2パスへ。
第1パスにそもそもファイルを置かない運用は無い」。

1つ目の置き場所の表ごとに、**続けて**読めなかった回数を手元に数える(取り込みのたびに +1、読めたら 0 に戻す)。
読めなかった、に数えるのは:
    フォルダに届かない / ファイルが無い / ファイルを開けない(置き換え中・ロック・壊れ)/ 0行
`THRESHOLD` 回続いたときだけ、2つ目(第2パス)から**手元に無いロット・受注だけ**を足す(`sync_import`)。
2つ目で手元をまるごと入れ替えることはしない。
"""
from __future__ import annotations

import sqlite3
from datetime import datetime
from typing import Optional

from .logging_utils import get_logger

log = get_logger("lot_first_failures")

TABLE = "仕掛台帳_1つ目の失敗"
# 何回続けて読めなかったら2つ目から足すか(現場の判断)
THRESHOLD = 3
# 1回と数える間隔(秒)。取り込みは画面を開くたび・見張りのたびに走るので、間を空けずに数えると、上流がファイルを
# 置き換える数秒のあいだに3回に届いてしまう。前に数えてから `GAP_SEC` 秒たっていない失敗は数えない
GAP_SEC = 60


def ensure(conn: sqlite3.Connection) -> None:
    conn.execute(f'CREATE TABLE IF NOT EXISTS "{TABLE}" (表 TEXT PRIMARY KEY, 回数 INTEGER NOT NULL DEFAULT 0,'
                 " 最初 TEXT NOT NULL DEFAULT '', 最後 TEXT NOT NULL DEFAULT '', 理由 TEXT NOT NULL DEFAULT '')")


def failed(conn: sqlite3.Connection, table: str, why: str) -> tuple[int, bool]:
    """読めなかった。(続けての回数, 今回1回と数えたか) を返す。"""
    ensure(conn)
    now = datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    row = conn.execute(f'SELECT 回数, 最初, 最後 FROM "{TABLE}" WHERE 表 = ?', (table,)).fetchone()
    if row and int(row[0]) > 0 and row[2]:
        try:
            since_last = (datetime.now() - datetime.strptime(row[2], "%Y-%m-%d %H:%M:%S")).total_seconds()
        except ValueError:
            since_last = GAP_SEC
        if 0 <= since_last < GAP_SEC:
            return int(row[0]), False        # 間を空けずに続いた失敗は、同じ1回のうち
    count = (int(row[0]) if row else 0) + 1
    first = (row[1] if row and int(row[0]) > 0 else "") or now
    with conn:
        conn.execute(f'INSERT OR REPLACE INTO "{TABLE}" (表, 回数, 最初, 最後, 理由) VALUES (?,?,?,?,?)',
                     (table, count, first, now, why))
    log.warning("%s: 仕掛台帳の1つ目を読めません(%s回続けて): %s", table, count, why)
    return count, True


def succeeded(conn: sqlite3.Connection, table: str) -> None:
    """読めた。回数を 0 に戻す。"""
    ensure(conn)
    with conn:
        conn.execute(f'DELETE FROM "{TABLE}" WHERE 表 = ?', (table,))


def current(conn: sqlite3.Connection) -> list[dict]:
    """いま続けて読めていない表(設定の「いまの状態」に出す)。"""
    try:
        ensure(conn)
        rows = conn.execute(f'SELECT 表, 回数, 最初, 最後, 理由 FROM "{TABLE}" WHERE 回数 > 0 ORDER BY 表').fetchall()
    except sqlite3.Error:
        return []
    return [{"table": r[0], "count": int(r[1]), "since": r[2], "last": r[3], "why": r[4],
             "second_used": int(r[1]) >= THRESHOLD} for r in rows]


def note(item: dict) -> Optional[str]:
    """1行の案内。"""
    if item["second_used"]:
        return (f"{item['table']}: 第1パスが {item['count']}回続けて読めていません({item['since']} から。{item['why']})。"
                "手元に無いロット・受注だけを第2パスから足しています(手元は入れ替えていません)")
    return (f"{item['table']}: 第1パスが {item['count']}回続けて読めていません({item['since']} から。{item['why']})。"
            f"第2パスはまだ使っていません({THRESHOLD}回続いたら、手元に無い分だけ第2パスから足します)")
