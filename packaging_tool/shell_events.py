"""外枠(Rust)へ知らせる口(`bridge.py` が、外枠の下で動くときだけ差し込む)。

Rust へ移した区切りの持ち物を、Python の残りの処理から頼むときに使う(持ち主を2つにしないため)。
差し込まれていなければ(試験・外枠なし)何もせず False。
"""
from __future__ import annotations

import queue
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


# ------------------------------------------------------------------
# 頼んで、答えを待つ(Rust に移した持ち物へ書いてもらう)
# ------------------------------------------------------------------
class ShellGone(RuntimeError):
    """外枠が答えなかった(終わるところ・時間切れ)。"""


ASK_WAIT_SEC = 600.0
_answers: dict[int, "queue.Queue"] = {}            # 番号 → 届いたもの(("tell"|"answer"), 中身)
_next_ask = 0


def asking(part: str) -> bool:
    """この区切りの持ち主が外枠か(外枠の下で動いていて、Python に戻していない)。"""
    from . import rust_switch
    with _lock:
        if _sender is None:
            return False
    return rust_switch.rust_on(part)


def ask(what: str, *, conn: Any = None, wait: float = ASK_WAIT_SEC,
        progress: Optional[Callable[..., None]] = None, **fields: Any) -> dict:
    """外枠に仕事を頼んで、答え(辞書)を待つ。答えが来なければ `ShellGone`。

    `conn` を渡すと、先に確定する(開いたままの取引が、外枠の書き込みを待たせないように)。
    外枠の中で出た記録(`_log`)は、ここで Python のログに書く(ログの持ち主は1つ)。
    """
    global _next_ask
    if conn is not None and conn.in_transaction:
        conn.commit()
    inbox: queue.Queue = queue.Queue()
    with _lock:
        _next_ask += 1
        number = _next_ask
        _answers[number] = inbox
    try:
        if not send("ask", ask=number, what=what, body=fields):
            raise ShellGone("外枠につながっていません")
        while True:
            try:
                kind, answer = inbox.get(timeout=wait)
            except queue.Empty:
                raise ShellGone("外枠が答えませんでした") from None
            if kind == "answer":
                break
            # 途中の知らせは**頼んだスレッドで**受ける(`work_status` はスレッドごとに持つ)
            if "step" in answer:
                from . import work_status
                work_status.step(answer["step"], done=answer.get("done") or None, total=answer.get("total") or None)
            elif progress is not None:
                progress(answer["pct"], answer["message"], ok=answer["ok"])
    finally:
        with _lock:
            _answers.pop(number, None)
    if answer is None:
        raise ShellGone("外枠が閉じました")
    replay(answer.get("_log") or [])
    if answer.get("error"):
        raise RuntimeError(str(answer["error"]))
    return answer


def _deliver(number: int, kind: str, body: Optional[dict]) -> None:
    with _lock:
        inbox = _answers.get(number)
    if inbox is not None:
        inbox.put((kind, body))


def answered(number: int, answer: Optional[dict]) -> None:
    """外枠の答えが届いた(`bridge.py` の読み手が呼ぶ)。"""
    _deliver(number, "answer", answer)


def told(number: int, body: dict) -> None:
    """頼んだ仕事の途中の知らせ(進み具合・いま何をしているか)。"""
    _deliver(number, "tell", body)


def give_up() -> None:
    """外枠が閉じた。待っているものを放す。"""
    with _lock:
        waiting = list(_answers)
    for number in waiting:
        _deliver(number, "answer", None)


def replay(notes: list) -> None:
    """外枠の中で出た記録を Python のログへ(続いているしくじりの数え方も `trouble` の1か所)。"""
    import logging

    from . import trouble
    for n in notes:
        log = logging.getLogger(str(n.get("name") or "shell"))
        kind = n.get("note")
        if kind == "once":
            trouble.once(log, n["key"], n["kind"], "%s", n["message"], every=float(n["every"]))
        elif kind == "failed":
            trouble.failed(log, n["key"], n["kind"], n["what"], n["reason"])
        elif kind == "ok":
            trouble.ok(log, n["key"])
        else:
            log.log(getattr(logging, str(n.get("level")), logging.INFO), "%s", n.get("message"))
