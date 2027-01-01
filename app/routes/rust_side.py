"""外枠(Rust)だけが呼ぶ口(docs/Rust移行台帳.md)。画面からは来ない(外枠が `/api/_rust/` を断る)。

Rust に移した区切りが、まだ Python に残っている持ち物(共有からの取り込み・下書き・権限)を使うときに呼ぶ。
"""
from __future__ import annotations

from flask import Blueprint, jsonify, request

from packaging_tool import data_sync, modes
from packaging_tool.logging_utils import get_logger

from .. import current_mode, get_db

log = get_logger("app.routes.rust_side")
bp = Blueprint("rust_side", __name__)


def _field_state() -> dict:
    from .warehouse import _drafts_sig, _order_why
    return {"order_why": _order_why() if current_mode() == modes.FIELD else "", "drafts_sig": _drafts_sig()}


@bp.post("/api/_rust/catch-up")
def catch_up():
    """発注まわりを共有から取り込み直す。`{"wait": "page"|"button"|"action", "force": bool}`"""
    body = request.get_json(silent=True) or {}
    wait = {"page": data_sync.PAGE_WAIT_SEC, "button": data_sync.BUTTON_WAIT_SEC}.get(
        body.get("wait"), data_sync.ACTION_WAIT_SEC)
    conn = get_db()
    try:
        got = data_sync.catch_up(wait, force=bool(body.get("force")), conn=conn)
    except Exception as exc:                        # noqa: BLE001 - 手元の状態で続ける
        log.exception("取り込み直しに失敗(手元の状態で続けます)")
        return jsonify({"error": str(exc)})
    got = got or data_sync.pending_refresh()
    for message in got.errors:
        log.warning("発注の取り込み直し: %s", message)
    return jsonify({"refresh": {"updated": got.updated, "looked": got.looked, "errors": list(got.errors),
                                "message": got.message(), "pending": got.pending}, **_field_state()})


@bp.post("/api/_rust/after-write")
def after_write():
    """手元に書いたあと。共有へ送り始め、共有が見えなければ添える一言を返す(`{"note": true}` のとき)。"""
    body = request.get_json(silent=True) or {}
    data_sync.write_back_in_background()
    return jsonify({"note": data_sync.queued_note() if body.get("note") else ""})
