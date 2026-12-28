"""メモの未送信の変更の控え(VER4.9.10。案A)── この PC の手元のフォルダに、シートごとに1つのファイル

現場の決め:「メモの未送信の変更は、打っている途中で --stop --force・Python が落ちたとき・PC の電源が切れたとき
(最後の約1秒は除く)・ポートが変わったときにも失わない」。

前はブラウザの localStorage にだけ置いていた。ブラウザ版のアドレス(ポート)が変わると読めなくなる。
ここでは手元のデータのフォルダ(`%LOCALAPPDATA%\\PackagingTool\\data\\memo_backup\\<シートID>.json`)に置く。

    {"rev": 12, "ops": [...], "at": 1767000000000}

- **書いてから入れ替える**(一時ファイルに書き、ディスクへ確かに書いてから名前を替える)。途中で電源が切れても、
  前の控えか新しい控えのどちらかが残り、壊れたファイルにはならない
- 変更が無くなった(保存が通った・利用者が捨てた)ら消す
- **形は Rust の外枠(第1段)からも同じものを書く**。Python が落ちていても、外枠が控えを受けて書けるように
  (ファイルにしてあるのはそのため。DB の表にすると、外枠と Python が同じ DB を同時に書くことになる)
"""
from __future__ import annotations

import json
import os
import re
import time
from pathlib import Path
from typing import Any, Optional

from . import app_config
from .logging_utils import get_logger

log = get_logger("memo_backup")

DIRNAME = "memo_backup"
# 1シートの控えの上限(壊れた要求で大きなファイルを書かない)。メモの保存の上限より大きめ
MAX_BYTES = 8 * 1024 * 1024
_ID = re.compile(r"^\d{1,12}$")


def folder() -> Path:
    return app_config.local_dir("data") / DIRNAME


def _path(sheet_id: Any) -> Path:
    text = str(sheet_id)
    if not _ID.match(text):
        raise ValueError(f"シートIDが不正です: {sheet_id!r}")
    return folder() / f"{text}.json"


def read(sheet_id: Any) -> Optional[dict]:
    """控え。無い・読めないときは None(読めないファイルは消さない ── 人が見られるように残す)。"""
    path = _path(sheet_id)
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return None
    except (OSError, ValueError) as exc:
        log.warning("メモの控えを読めません: %s: %s", path, exc)
        return None
    if not isinstance(data, dict) or not isinstance(data.get("ops"), list) or not data["ops"]:
        return None
    return data


def write(sheet_id: Any, rev: Any, ops: list, at: Optional[int] = None) -> bool:
    """控えを書く。`ops` が空なら消す。書いたら True。"""
    path = _path(sheet_id)
    if not ops:
        remove(sheet_id)
        return True
    body = json.dumps({"rev": int(rev or 0), "ops": ops, "at": int(at or time.time() * 1000)},
                      ensure_ascii=False).encode("utf-8")
    if len(body) > MAX_BYTES:
        raise ValueError("控えが大きすぎます")
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(f".{os.getpid()}.tmp")
    with open(tmp, "wb") as handle:
        handle.write(body)
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(tmp, path)
    return True


def remove(sheet_id: Any) -> None:
    try:
        _path(sheet_id).unlink()
    except FileNotFoundError:
        pass
    except OSError as exc:
        log.warning("メモの控えを消せません: %s: %s", sheet_id, exc)


def import_missing(items: dict) -> int:
    """ブラウザに残っていた控え(`memo.backup.<ID>`)を移す(案B)。**手元にもうある控えは上書きしない。** 移した数。"""
    moved = 0
    for sheet_id, value in (items or {}).items():
        try:
            if read(sheet_id) is not None:
                continue
            data = json.loads(value) if isinstance(value, str) else value
            if isinstance(data, dict) and isinstance(data.get("ops"), list) and data["ops"]:
                write(sheet_id, data.get("rev"), data["ops"], data.get("at"))
                moved += 1
        except (ValueError, OSError) as exc:
            log.warning("ブラウザの控えを移せません: %s: %s", sheet_id, exc)
    if moved:
        log.info("ブラウザに残っていたメモの控えを %s件 手元へ移しました", moved)
    return moved
