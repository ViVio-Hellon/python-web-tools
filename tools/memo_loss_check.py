#!/usr/bin/env python3
"""メモの未送信の変更を失わないことを、本物の exe とブラウザで確かめる(VER4.10.0)

現場の決め:「メモの未送信の変更は、次の場合にも失わないことを試験で確かめる:
打っている途中で --stop --force、Python が落ちたとき、PC の電源が切れたとき(最後の約1秒は除く)、
ポートが変わったとき」。

    python tools/memo_loss_check.py --exe src-tauri/target/release/PackagingTool.exe

場面ごとに、保存が届かない状態(保存の要求だけを止める)でセルに打ち、約1.5秒待ってから:

    force   … exe --stop --force
    crash   … Python だけを強制終了(タスクマネージャーで落とすのと同じ)
    power   … exe と Python をまとめて強制終了(電源が切れたのと同じ。ブラウザも捨てる)

そのあと**新しいブラウザ(localStorage は空)**で起動し直す。ブラウザ版のポートは起動のたびに変わるので、
どの場面も「ポートが変わったとき」を兼ねる。開いたメモに「保存できなかった変更が残っています」が出て、
戻して保存すると打った字が残っていれば合格。

置き場所は毎回新しい一時フォルダ(PACKAGING_TOOL_LOCAL_DIR)。共有・実データには触らない
(取り込みは設定で止める)。Playwright(Chromium)を使う。配らない。
"""
from __future__ import annotations

import argparse
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def start(exe: Path, env: dict) -> tuple[subprocess.Popen, dict]:
    proc = subprocess.Popen([str(exe), "--browser", "--launcher-protocol", "1"], env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL)
    end = time.time() + 300
    while time.time() < end:
        line = proc.stdout.readline()
        if not line:
            break
        event = json.loads(line.decode("utf-8"))
        if event.get("event") == "ready":
            return proc, event
        if event.get("event") == "error":
            raise SystemExit(f"起動できませんでした: {event}")
    raise SystemExit("ready が来ませんでした")


def python_pids(exe_pid: int) -> list[int]:
    """exe が起こした Python の番号。"""
    if os.name == "nt":
        out = subprocess.run(["powershell", "-NoProfile", "-Command",
                              f"(Get-CimInstance Win32_Process -Filter \"ParentProcessId={exe_pid}\").ProcessId"],
                             capture_output=True, text=True).stdout
    else:
        out = subprocess.run(["pgrep", "-P", str(exe_pid)], capture_output=True, text=True).stdout
    return [int(x) for x in out.split() if x.strip().isdigit()]


def kill(pid: int) -> None:
    if os.name == "nt":
        subprocess.run(["taskkill", "/F", "/PID", str(pid)], capture_output=True)
    else:
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass


def type_and_hold(page, url: str, text: str) -> None:
    """保存が届かない状態で打つ(閉じる瞬間の送り直しも届かない)。控えは外枠へ送られる。"""
    page.route("**/api/memo/sheets/*/save*", lambda route: route.abort())
    page.goto(url + "memo", wait_until="domcontentloaded")
    page.wait_for_selector("#mView", timeout=60_000)
    page.wait_for_timeout(1500)
    page.locator("#mView").click(position={"x": 20, "y": 10})
    page.keyboard.type(text)
    page.keyboard.press("Enter")
    page.wait_for_timeout(1500)                       # 「最後の約1秒は除く」


def restored(page, url: str) -> str:
    page.goto(url + "memo", wait_until="domcontentloaded")
    page.wait_for_selector("dialog[open]", timeout=60_000)
    message = page.locator("dialog[open]").inner_text()
    if "保存できなかった変更が残っています" not in message:
        raise AssertionError(f"戻すかを訊かれませんでした: {message}")
    page.locator("dialog[open] button", has_text="戻して保存する").click()
    page.wait_for_timeout(2500)
    status = page.evaluate("() => document.getElementById('mStatus').textContent")
    cells = page.evaluate("""async () => {
        const list = await (await fetch('/api/memo/sheets')).json();
        const sheet = await (await fetch('/api/memo/sheets/' + list.sheets[0].id)).json();
        return sheet.cells.map((c) => c.v);
    }""")
    return f"{status.strip()} / セル {cells}"


def scenario(exe: Path, how: str, browser) -> str:
    local = Path(tempfile.mkdtemp(prefix=f"pt_memo_{how}_"))
    env = dict(os.environ, PACKAGING_TOOL_LOCAL_DIR=str(local), PACKAGING_TOOL_QUIET="1")
    # 取り込みは止める(共有へ見に行かない)
    (local / "data").mkdir(parents=True)
    (local / "data" / "user_config.json").write_text(json.dumps({"auto_import_on_start": False}), encoding="utf-8")
    text = f"控え{how}"
    proc, ready = start(exe, env)
    first_url = ready["url"]
    ctx = browser.new_context()
    type_and_hold(ctx.new_page(), first_url, text)
    if how == "force":
        done = subprocess.run([str(exe), "--stop", "--force"], env=env, capture_output=True, timeout=60)
        assert done.returncode == 0, done.stdout
    elif how == "crash":
        for pid in python_pids(proc.pid):
            kill(pid)
        time.sleep(2)
        subprocess.run([str(exe), "--stop", "--force"], env=env, capture_output=True, timeout=60)
    elif how == "power":
        for pid in python_pids(proc.pid):
            kill(pid)
        kill(proc.pid)
    ctx.close()                                       # ブラウザの控え(localStorage)も捨てる
    proc.wait(timeout=60)
    proc2, ready2 = start(exe, env)
    try:
        assert ready2["url"] != first_url or how == "power", "ポートが変わる"
        ctx2 = browser.new_context()
        status = restored(ctx2.new_page(), ready2["url"])
        assert text in status, f"打った字が残っていません: {status}"
        ctx2.close()
        saved = sorted((local / "data" / "memo_backup").glob("*.json"))
        return f"{how}: 戻して保存 → {status.strip()} / 残った控え {len(saved)}件 / ポート {first_url} → {ready2['url']}"
    finally:
        subprocess.run([str(exe), "--stop", "--force"], env=env, capture_output=True, timeout=60)
        proc2.wait(timeout=60)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--exe", required=True)
    ap.add_argument("--only", choices=("force", "crash", "power"))
    args = ap.parse_args(argv)
    from playwright.sync_api import sync_playwright
    exe = Path(args.exe).resolve()
    failed = 0
    with sync_playwright() as pw:
        # 決まった Chromium を使うときは PT_CHROMIUM(開発の箱など)
        browser = pw.chromium.launch(executable_path=os.environ.get("PT_CHROMIUM") or None)
        for how in ([args.only] if args.only else ["force", "crash", "power"]):
            try:
                print("合格", scenario(exe, how, browser), flush=True)
            except Exception as exc:                  # noqa: BLE001 - 場面ごとに結果を出す
                failed += 1
                print("不合格", how, exc, flush=True)
        browser.close()
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
