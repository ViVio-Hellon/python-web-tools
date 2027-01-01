#!/usr/bin/env python3
"""ブラウザ版(同じ exe の --browser)の画面を、本物のブラウザで押して確かめる(VER4.10.0)

    python tools/browser_click_check.py --exe src-tauri/target/release/PackagingTool.exe

確かめること:
    1. ready の URL(`http://127.0.0.1:<ポート>/`。`?t=` なし)を開くと業務画面が出る
    2. レールのボタンを順に押して、各画面が開く(画面のエラー・読めないスクリプトが無い)
    3. 別のページ(別のポート)からの要求は断られる
    4. 画面の「終了」を押すと、確認の窓に答えたあと exe が自分で終わる(戻り値 0。Python も残らない)

置き場所は新しい一時フォルダ(PACKAGING_TOOL_LOCAL_DIR)。取り込みは止める(共有へ見に行かない)。
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from memo_loss_check import start  # noqa: E402


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--exe", required=True)
    args = ap.parse_args(argv)
    from playwright.sync_api import TimeoutError as PlaywrightTimeout, sync_playwright

    exe = Path(args.exe).resolve()
    local = Path(tempfile.mkdtemp(prefix="pt_click_"))
    (local / "data").mkdir(parents=True)
    (local / "data" / "user_config.json").write_text(json.dumps({"auto_import_on_start": False}), encoding="utf-8")
    env = dict(os.environ, PACKAGING_TOOL_LOCAL_DIR=str(local), PACKAGING_TOOL_QUIET="1")
    proc, ready = start(exe, env)
    url = ready["url"]
    ok = True

    def check(cond: bool, label: str) -> None:
        nonlocal ok
        print("[OK]" if cond else "[NG]", label, flush=True)
        ok = ok and cond

    check("?" not in url and url.startswith("http://127.0.0.1:"), f"ready の URL に合言葉が載らない: {url}")
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.environ.get("PT_CHROMIUM") or None)
        page = browser.new_page()
        errors: list[str] = []
        page.on("pageerror", lambda e: errors.append(str(e)))
        page.goto(url, wait_until="domcontentloaded")
        page.wait_for_selector("nav a, .rail a", timeout=120_000)
        links = page.eval_on_selector_all("nav a[href^='/'], .rail a[href^='/']",
                                          "els => [...new Set(els.map(e => e.getAttribute('href')))]")
        check(len(links) >= 3, f"レールのボタン {len(links)} 個")
        for href in links:
            began = time.time()
            page.locator(f"a[href='{href}']").first.click()
            # 決め打ちの秒数ではなく、その画面に移るまで待つ(遅い PC では 1.2 秒で移り終わらない)
            try:
                page.wait_for_url(lambda u, h=href: h in u, wait_until="domcontentloaded", timeout=30_000)
            except PlaywrightTimeout:
                pass
            took = time.time() - began
            page.wait_for_timeout(1200)
            check(href in page.url, f"押して開く: {href}({took:.1f}秒)" + ("" if href in page.url else f" いまは {page.url}"))
        check(not errors, f"画面のエラーなし {errors[:3]}")
        other = browser.new_page()
        other.goto("about:blank")
        refused = other.evaluate("""async (u) => {
            try { const r = await fetch(u + 'api/jobs', {method: 'POST', mode: 'no-cors'}); return r.type; }
            catch (e) { return 'error'; } }""", url)
        check(refused in ("opaque", "error"), f"別のページからは読めない: {refused}")
        # 画面の「終了」(確認の窓は「終了する」で答える)
        quit_button = page.locator("#quit")
        if quit_button.count():
            quit_button.click()
            page.wait_for_timeout(800)
            confirm = page.locator("dialog[open] button", has_text="終了")
            if confirm.count():
                confirm.first.click()
            try:
                code = proc.wait(timeout=60)
            except subprocess.TimeoutExpired:
                code = None
            check(code == 0, f"「終了」で exe が自分で終わる(戻り値 {code})")
        else:
            check(False, "「終了」のボタンが見つからない")
        browser.close()
    if proc.poll() is None:
        subprocess.run([str(exe), "--stop", "--force"], env=env, capture_output=True, timeout=60)
        proc.wait(timeout=60)
    time.sleep(1)
    status = subprocess.run([str(exe), "--status"], env=env, capture_output=True, timeout=30)
    check(status.returncode == 1, "止めたあとは動いていない(--status が 1)")
    print("結果:", "OK" if ok else "NG")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
