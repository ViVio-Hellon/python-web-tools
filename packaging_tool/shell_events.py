"""外枠(Rust)へ知らせる口(`bridge.py` が、外枠の下で動くときだけ差し込む)。

Rust へ移した区切りの持ち物を、Python の残りの処理から頼むときに使う(持ち主を2つにしないため)。
差し込まれていなければ(試験・外枠なし)何もせず False。
"""
from __future__ import annotations

import threading
from typing import Any, Callable, Optional

_lock = threading.Lock()
_sender: Optional[Callable[..., None]] = None


def set_sender(sender: Optional[Callable[..., None]]) -> None:
    global _sender
    with _lock:
        _sender = sender


def send(event: str, **fields: Any) -> bool:
    with _lock:
        sender = _sender
    if sender is None:
        return False
    try:
        sender(event, **fields)
    except (BrokenPipeError, OSError):
        return False
    return True
