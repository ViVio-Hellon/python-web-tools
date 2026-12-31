"""区切りごとに「Rust で答えるか、Python に戻すか」(docs/Rust移行台帳.md の決まり 7)。

外枠(`src-tauri/core/src/switch.rs`)と同じ決め方。Python に戻すには、次のどちらかに区切りの番号を書く:
    この端末   … `<ローカル領域>\\data\\rust_off.txt`(1行に1つ。`全部` で全部。`#` から後は覚え書き)
    配る一式   … `config/app.json` の `"rust_off": ["業10"]`
外枠の下で動いていないとき(試験・古い入口)は、Rust は居ないので、どれも Python が答える。
"""
from __future__ import annotations

from . import app_config


def off_file():
    return app_config.local_root() / "data" / "rust_off.txt"


def _listed(text: str, part: str) -> bool:
    for line in text.splitlines():
        name = line.split("#", 1)[0].strip()
        if name in (part, "全部"):
            return True
    return False


def rust_on(part: str) -> bool:
    """この区切りを Rust で答える設定か(外枠の下で動いているかは見ない)。"""
    try:
        if _listed(off_file().read_text(encoding="utf-8").lstrip("\ufeff"), part):
            return False
    except (OSError, ValueError):
        pass
    try:
        listed = app_config.load().get("rust_off") or []
    except Exception:                             # noqa: BLE001 - 読めなければ Rust で答える(外枠と同じ)
        listed = []
    return not any(x in (part, "全部") for x in listed if isinstance(x, str))
