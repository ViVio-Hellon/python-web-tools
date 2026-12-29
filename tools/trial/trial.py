"""「試しに起動.bat」の中身。**設定とデータの写しだけ**を使って、梱包資材総合ツールを起動する(VER4.10.0)

- この PC の設定・手元のデータ(%LOCALAPPDATA%\\PackagingTool)と、設定に入っている共有の台帳・マスタを
  「試し用データ」フォルダへ**写す**。元のファイルは読むだけで、何も書かない
- 写した設定の置き場所(共有フォルダ・書き出し先・ログの出力先など)は、全部「試し用データ」の中の写しへ
  書き換える。**試しの操作(発注・受払・作業済みの印など)は共有へ届かない**
- 配布設定(ツールの直下の 配布設定\\)は読ませない(共有の置き場所が入っているため)
- 2回目からは前の写しをそのまま使う。写し直すときは「試し用データ」フォルダを消してから起動する
- 共有に届かず、手元のデータも無い PC では、空のまま起動する(画面が「未取り込み」を知らせる)

標準ライブラリだけで動く。作りは Coil-tools の tools/trial/trial.py とそろえてある。
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
TOP = HERE.parent
TOOL = TOP / "資材ツール"
TRIAL = TOP / "試し用データ"
DONE = TRIAL / "写しました.txt"
LOCAL_NAME = "PackagingTool"
#: 写さないもの(その端末の記録・動いている印・翻訳済みの .py・作業の写し)
SKIP = ("logs", "runtime", "pycache", "__pycache__", "work", "cache", "*.lock", "*.log", "EBWebView")
WINDOWS = os.name == "nt"

#: 置き場所の設定(`packaging_tool/config.py` の KEY_*)と、既定の場所。既定が None のものは設定が無ければ使わない
PLACES = {
    "master_db_dir": r"\\nlmfangyshrd\各課共有\0130_日軽稲沢\梱包課\AIM\【■】_参照用ファイル",
    "accdb_dir": None,
    "lot_db_dir": r"\\nlmsrvngy03\Read\【New】仕掛\台帳",
    "lot_db_dir2": None,
    "ls4_db_dir": None,
    "nippou_db_dir": None,
    "kanban_db_dir": None,
    "threshold_db_dir": None,
}
#: 写すファイルの種類と、1つの上限(大きなものは写さない)
SUFFIXES = (".sqlite3", ".db", ".accdb", ".mdb", ".json", ".csv")
MAX_FILE = 300 * 1024 * 1024


def say(text: str) -> None:
    try:
        print(text, flush=True)
    except UnicodeEncodeError:
        # コンソールが日本語を出せない(英語の Windows など)。表示できない字は置き換えて続ける
        data = (text + "\n").encode(sys.stdout.encoding or "ascii", "replace")
        sys.stdout.buffer.write(data)
        sys.stdout.flush()


def local_copy() -> Path:
    return TRIAL / "手元の写し" / LOCAL_NAME


def shared_copy(key: str) -> Path:
    return TRIAL / "共有の写し" / key


def copy_folder_files(src: Path, dest: Path) -> int:
    """直下のデータのファイルだけを写す(下のフォルダ・大きなファイルは写さない)。写した数。"""
    dest.mkdir(parents=True, exist_ok=True)
    count = 0
    try:
        items = sorted(src.iterdir())
    except OSError as exc:
        say(f"  届きません({src}): {exc}")
        return 0
    for item in items:
        try:
            if item.is_file() and item.suffix.lower() in SUFFIXES and item.stat().st_size <= MAX_FILE:
                shutil.copy2(item, dest / item.name)
                count += 1
        except OSError as exc:
            say(f"  写せませんでした({item}): {exc}")
    say(f"  写しました: {src}({count}件)")
    return count


def settings_path() -> Path:
    return local_copy() / "data" / "user_config.json"


def prepare() -> None:
    if DONE.is_file():
        say(f"前に写したものを使います: {TRIAL}")
        return
    if TRIAL.exists():
        shutil.rmtree(TRIAL)                       # 途中でやめた写し(この道具が作るフォルダだけ)
    base = os.environ.get("LOCALAPPDATA" if WINDOWS else "XDG_DATA_HOME") or ""
    src = Path(base) / LOCAL_NAME if base else None
    say("この PC の設定と手元のデータを写しています…")
    if src is not None and src.is_dir():
        shutil.copytree(src, local_copy(), ignore=shutil.ignore_patterns(*SKIP))
        say(f"  写しました: {src}")
    else:
        local_copy().mkdir(parents=True)
        say("  この PC にはまだ手元のデータがありません")
    path = settings_path()
    try:
        settings = json.loads(path.read_text(encoding="utf-8-sig")) if path.is_file() else {}
    except (OSError, ValueError):
        settings = {}
    say("共有の台帳とマスタを写しています(届かないときは少し時間がかかります)…")
    for key, default in PLACES.items():
        value = settings.get(key) if isinstance(settings.get(key), str) and settings.get(key).strip() else default
        if value is None:
            settings.pop(key, None)
            continue
        copy_folder_files(Path(value.strip()), shared_copy(key))
        settings[key] = str(shared_copy(key))
    # 書き出し先・発注CSV・ログの出力先は写しの中へ(写しの外へ書かない)
    for key, name in (("export_dir", "書き出し"), ("order_csv_dir", "書き出し"), ("log_dir", "ログ")):
        settings[key] = str(TRIAL / name)
        (TRIAL / name).mkdir(parents=True, exist_ok=True)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(settings, ensure_ascii=False, indent=2), encoding="utf-8")
    DONE.write_text("このフォルダは「試しに起動.bat」が作った写しです。消すと、次の起動で写し直します。\n",
                    encoding="utf-8-sig")


def trial_env() -> dict:
    env = {k: v for k, v in os.environ.items() if not k.startswith("PACKAGING_TOOL_")}
    master = shared_copy("master_db_dir")
    env.update(
        PACKAGING_TOOL_ROOT=str(TOOL),
        PACKAGING_TOOL_LOCAL_DIR=str(local_copy()),
        # 配布設定(共有の置き場所が入っている)を読ませない
        PACKAGING_TOOL_DISTRIBUTION_DIR=str(TRIAL / "配布設定"),
        # 設定が消えても既定の共有へ行かないように、既定も写しへ向ける
        PACKAGING_TOOL_MASTER_DB_DIR=str(master),
        PACKAGING_TOOL_LOT_DB_DIR=str(shared_copy("lot_db_dir")),
        PACKAGING_TOOL_KANBAN_DB_DIR=str(master),
        PACKAGING_TOOL_THRESHOLD_DB_DIR=str(master),
        PACKAGING_TOOL_EXPORT_DIR=str(TRIAL / "書き出し"),
        WEBVIEW2_USER_DATA_FOLDER=str(TRIAL / "窓"),
    )
    for name in ("PACKAGING_TOOL_PYTHON", "PACKAGING_TOOL_QUIET"):
        if os.environ.get(name):
            env[name] = os.environ[name]
    env.setdefault("PACKAGING_TOOL_PYTHON", sys.executable)
    return env


def main() -> int:
    exe = TOOL / "梱包資材総合ツール.exe"
    if os.environ.get("PACKAGING_TOOL_TEST_EXE"):
        exe = Path(os.environ["PACKAGING_TOOL_TEST_EXE"])
    if not exe.is_file():
        say(f"[エラー] {exe} が見つかりません。zip を全部展開してから起動してください。")
        return 1
    args = sys.argv[1:]
    if "--status" in args or "--stop" in args:     # 自動の確認用(写しは作らない)
        return subprocess.run([str(exe), *args], env=trial_env(), cwd=str(TOP)).returncode
    prepare()
    (TRIAL / "配布設定").mkdir(parents=True, exist_ok=True)
    subprocess.Popen([str(exe), *args], env=trial_env(), cwd=str(TRIAL), close_fds=True,
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    say("起動しました。この窓は閉じます。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
