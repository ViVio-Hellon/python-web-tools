"""画面の覚え(VER4.9.10)── 画面がこの PC に覚えておく小さな値。前はブラウザの localStorage に置いていた

ブラウザ版のアドレス(ポート)が毎回変わるようになると(連携契約 v1 §4)、localStorage は起動のたびに空になる。
残す必要のある値は、先にこの表(手元の DB)へ移す。置き場所の意味は前と同じ「この PC のこの利用者だけ」
(手元の DB は `%LOCALAPPDATA%\\PackagingTool` にある)。共有へは送らない。

    キー(前の localStorage のキーのまま)   値(文字列)   更新日時

残す値(照合報告 3): `pt.draft.*`(打ちかけ)・`warehouse:cutSeen`・`memo.lastSheet`・`memo.print`・`lotPlans.folded`。
メモの未送信の変更(`memo.backup.*`)は別の置き場所(`memo_backup`)。
"""
from __future__ import annotations

import sqlite3
from datetime import datetime
from typing import Iterable

from .logging_utils import get_logger

log = get_logger("client_store")

TABLE = "画面の覚え"
# 預かるキーの頭(ほかのキーは断る)
PREFIXES = ("pt.draft.", "warehouse:cutSeen", "memo.lastSheet", "memo.print", "lotPlans.folded")
MAX_VALUE = 256 * 1024
MAX_KEYS = 2000


def allowed(key: str) -> bool:
    return isinstance(key, str) and 0 < len(key) <= 300 and key.startswith(PREFIXES)


def ensure(conn: sqlite3.Connection) -> None:
    conn.execute(f'CREATE TABLE IF NOT EXISTS "{TABLE}" (キー TEXT PRIMARY KEY, 値 TEXT NOT NULL, '
                 "更新日時 TEXT NOT NULL DEFAULT '')")


def all_values(conn: sqlite3.Connection) -> dict[str, str]:
    try:
        ensure(conn)
        return {r[0]: r[1] for r in conn.execute(f'SELECT キー, 値 FROM "{TABLE}"')}
    except sqlite3.Error as exc:
        log.warning("画面の覚えを読めません: %s", exc)
        return {}


def apply(conn: sqlite3.Connection, set_items: dict | None = None, delete: Iterable[str] = (),
          *, only_missing: bool = False) -> int:
    """書く(`only_missing` なら、もうあるキーは上書きしない = ブラウザからの移し)。書いた数。"""
    ensure(conn)
    now = datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    done = 0
    with conn:
        for key in delete or ():
            if allowed(key):
                conn.execute(f'DELETE FROM "{TABLE}" WHERE キー = ?', (key,))
                done += 1
        for key, value in (set_items or {}).items():
            if not allowed(key) or not isinstance(value, str) or len(value) > MAX_VALUE:
                continue
            if only_missing:
                cur = conn.execute(f'INSERT OR IGNORE INTO "{TABLE}" (キー, 値, 更新日時) VALUES (?,?,?)',
                                   (key, value, now))
                done += cur.rowcount
            else:
                conn.execute(f'INSERT OR REPLACE INTO "{TABLE}" (キー, 値, 更新日時) VALUES (?,?,?)',
                             (key, value, now))
                done += 1
        count = conn.execute(f'SELECT COUNT(*) FROM "{TABLE}"').fetchone()[0]
        if count > MAX_KEYS:
            # 打ちかけの古いものから捨てる(打ちかけは 14日で消える決まり。表が膨らみ続けないように)
            conn.execute(f'DELETE FROM "{TABLE}" WHERE キー IN (SELECT キー FROM "{TABLE}" '
                         f"WHERE キー LIKE 'pt.draft.%' ORDER BY 更新日時 LIMIT ?)", (count - MAX_KEYS,))
    return done
