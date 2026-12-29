"""外枠(PackagingTool.exe)から起こされているか。外枠の種類・番号・ポート(VER4.10.0)

業務の処理は Python のままだが、**入口は外枠(Rust)1つ**になった(docs/デスクトップ版.md)。
外枠は Python を子として起こし、次の環境変数で自分の身元を渡す(作りは Coil-tools とそろえてある)。

    PACKAGING_TOOL_KIND         desktop(窓)/ browser(ブラウザ版)
    PACKAGING_TOOL_EXE_PID      外枠のプロセス番号(4.9.10 までの窓からある名前のまま)
    PACKAGING_TOOL_SHELL_PORT   ブラウザ版の待ち受けポート(窓は 0)
    PACKAGING_TOOL_DIAGNOSTIC   1 なら細かいログまで残す

【なぜ番号を外枠のものにするのか】ランチャーが見張る・止める相手は外枠なので、`/api/health` の
`pid` は外枠の番号でなければならない(連携契約 v1 §4)。画面は「開いたときの番号」と心拍の返事の
番号を比べて「アプリが開き直された」と判断するので、**番号を出す所は全部ここを通す**。

`PACKAGING_TOOL_KIND` が無いときは 4.9.10 までの窓(番号だけ渡す)か、外枠なしで動いている(試験・開発)。
"""
from __future__ import annotations

import os

DESKTOP = "desktop"
BROWSER = "browser"


def kind() -> str:
    """desktop / browser。外枠(4.10.0 以降)から起こされていなければ空。"""
    value = os.environ.get("PACKAGING_TOOL_KIND", "").strip()
    return value if value in (DESKTOP, BROWSER) else ""


def _number(name: str) -> int:
    try:
        return max(0, int(os.environ.get(name, "") or 0))
    except ValueError:
        return 0


def pid() -> int:
    """画面・確認に出すプロセス番号。外枠から起こされていれば外枠の番号。"""
    return (_number("PACKAGING_TOOL_EXE_PID") if kind() else 0) or os.getpid()


def port() -> int:
    return _number("PACKAGING_TOOL_SHELL_PORT") if kind() == BROWSER else 0


def diagnostic() -> bool:
    return os.environ.get("PACKAGING_TOOL_DIAGNOSTIC", "").strip() == "1"
