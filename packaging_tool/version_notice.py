"""新しい版で最初に開いたときの一言(VER4.10.0。照合報告「移しの版」の決め)

VER4.10.0 からブラウザ版のアドレス(ポート)が起動のたびに変わる。前の版(決まったポート)のブラウザに
だけ残っていたメモの控えは、新しいアドレスからは読めない。VER4.9.10 でメモを開いた PC は手元のフォルダへ
移してあるが、開かなかった PC には残っている場合がある。**最初に開いたときに一度だけ**、そのことと見る方法を
知らせる(画面の心拍で渡す一言。`remote_stop.user_note`)。
"""
from __future__ import annotations

from . import app_config
from .logging_utils import get_logger

log = get_logger("version_notice")

MARK = "notice_4.10.0.txt"
TEXT = ("この版からブラウザ版のアドレスが起動のたびに変わります。前の版で送れなかったメモの変更が"
        "残っている場合は、メモを開くと「戻して保存しますか」と出ます。出ないときは、前の版でメモを"
        "一度開いた PC の分だけが移っています(管理者にお知らせください)。")


def tell_once() -> bool:
    """まだ知らせていなければ知らせる。知らせたら True。"""
    path = app_config.local_dir("data") / MARK
    if path.exists():
        return False
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("VER4.10.0 の一言を知らせました\n", encoding="utf-8")
    except OSError as exc:
        log.warning("一言の印を書けません(次の起動でもう一度知らせます): %s", exc)
    from . import remote_stop
    remote_stop.user_note(TEXT)
    return True
