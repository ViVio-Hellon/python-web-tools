"""止めてよいかの判定(連携契約 v1 §6。VER4.10.0)── 処理中・保存していない入力・管理者以外停止モード

外枠(Rust)の `--stop` と、外枠の状態(`--status` の busy)は、ここで決めた答えを使う
(作りは Coil-tools の `common/control_state.py` とそろえてある)。**外から止める頼みが来ても、画面に
確認の窓は出さない**(だれも見ていない画面で止まり続けるため)。残っていれば 3 で断り、名前を返す。

    残っているもの    保存していない図(配置図・保管位置マップ)・送っていない倉庫送信の下書き・処理中のもの
    メモ              画面が打つたびに外枠へ控えを送り、外枠がファイルに書く(`src-tauri/core/src/memo.rs`)。
                      止めても失わないので、ここでは数えない

管理者以外停止モード中(照合報告 9 の決め):
    ふつうの --stop   今までどおり断る(3。理由は1行)
    --stop --force    保存していない図・下書きの控えを残してから止める。控えを残せなければ止めずに 1
"""
from __future__ import annotations

import sys
import threading
from typing import Any, Callable

from .logging_utils import get_logger

log = get_logger("control_state")

#: 止めてよい / 止めない(処理中・未保存)/ 止められない。外枠の終了コードと同じ
STOP, REFUSE, FAIL = 0, 3, 1

TICK_SEC = 1.0


def _unsaved() -> dict:
    """保存していない図と、送っていない倉庫送信の下書き {鍵: 呼び名}(止めると消える)。"""
    out: dict = {}
    try:
        from app.routes.health import unsaved_edits
        out.update(unsaved_edits())
    except Exception:                                 # noqa: BLE001 - 本体を組み立てる前・失敗した後
        pass
    try:
        from . import stop_keep
        out.update(stop_keep.pending_orders_left())
    except Exception:                                 # noqa: BLE001
        pass
    return out


def _busy() -> list:
    try:
        from app.routes.health import _running_jobs
        return list(_running_jobs())
    except Exception:                                 # noqa: BLE001
        return []


def left() -> list:
    """残っているもの(外枠の `--status` に出す名前)。"""
    return [f"保存していない変更({name})" for name in _unsaved().values()] + _busy()


def admin_stop() -> bool:
    """この PC が管理者以外停止のお願いを受けているか(メモリだけを見る)。"""
    mod = sys.modules.get("packaging_tool.remote_stop")
    get = getattr(mod, "get", None)                   # 起動の途中は、まだ読み込みかけのことがある
    watcher = get() if get is not None else None
    return watcher is not None and watcher.request is not None


def decide(force: bool) -> tuple:
    """外から止める頼みへの答え `(コード, 1行の理由)`。"""
    from . import remote_stop, stop_keep

    refusal = remote_stop.stop_bat_refusal()
    in_admin_stop = bool(refusal) or admin_stop()
    if force:
        if in_admin_stop:
            wanted = _unsaved()
            try:
                saved = stop_keep.save_unsaved()
            except Exception as exc:                  # noqa: BLE001 - 残せなければ止めない
                log.warning("控えを残せませんでした: %s", exc)
                saved = []
            if len(saved) < len(wanted):
                return FAIL, ("管理者以外停止モード中で、保存していない変更の控えを残せないので止めませんでした"
                              f"(控えの場所: {stop_keep.keep_dir()})")
            if saved:
                return STOP, f"控えに残して終了します: {'、'.join(saved)}"
        return STOP, "終了します"
    if refusal:
        return REFUSE, refusal.split("\n")[0]
    if in_admin_stop:
        return REFUSE, "管理者以外停止モード中のため、ふつうの停止はしません(強制で止めるときは --force)"
    unsaved = _unsaved()
    if unsaved:
        return REFUSE, f"保存していない変更があります: {'、'.join(unsaved.values())}"
    running = _busy()
    if running:
        return REFUSE, f"処理中です: {'、'.join(running)}"
    return STOP, "終了します"


def answer(force: bool) -> dict:
    """`decide` の答えを外枠へ返す形で。"""
    code, message = decide(force)
    log.info("外からの停止の頼み(force=%s): %s %s", force, code, message)
    return {"ok": True, "code": code, "message": message, "pages": 0}


def start(report: Callable[[list, bool], None]) -> threading.Event:
    """変わるたびに `report(残っているもの, 管理者以外停止中か)` を呼ぶ。返した Event を立てると止まる。"""
    halt = threading.Event()

    def loop() -> None:
        last: Any = None
        while not halt.is_set():
            try:
                now = (left(), admin_stop())
                if now != last:
                    report(*now)
                    last = now
            except OSError:
                return                                # 外枠が先に終わった
            except Exception:                         # noqa: BLE001 - 見張りは止めない
                log.exception("様子を確かめられませんでした(次に確かめます)")
            halt.wait(TICK_SEC)

    threading.Thread(target=loop, name="control-state", daemon=True).start()
    return halt
