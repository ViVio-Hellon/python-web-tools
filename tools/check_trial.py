#!/usr/bin/env python3
"""「試しに起動.bat」の一式が、**写しだけで**起動・停止できることを確かめる(VER4.10.0。配らない)

    python tools/check_trial.py --trial trial

見本の「この PC の設定」と「共有フォルダ」を一時フォルダに作り、一式の `中身/trial.py` で起動する
(Windows では本物の「試しに起動.bat」から)。使えるようになるまで待って止め、元の設定と共有のファイルが
1バイトも変わっていないこと・写しの設定の置き場所が全部「試し用データ」の中を指すことを確かめる。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def digest(folder: Path) -> dict:
    return {str(p): hashlib.sha1(p.read_bytes()).hexdigest() for p in sorted(folder.rglob("*")) if p.is_file()}


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--trial", required=True)
    args = ap.parse_args(argv)
    trial = Path(args.trial).resolve()
    work = Path(tempfile.mkdtemp(prefix="pt_trial_"))
    home, share = work / "home", work / "share"
    (home / "PackagingTool" / "data").mkdir(parents=True)
    share.mkdir()
    (share / "梱包資材マスタ.sqlite3").write_bytes(b"sample")
    (home / "PackagingTool" / "data" / "user_config.json").write_text(json.dumps(
        {"master_db_dir": str(share), "lot_db_dir": str(share), "auto_import_on_start": False}), encoding="utf-8")
    # 比べるのはツールの設定と共有だけ(開いたブラウザは仮の LOCALAPPDATA に自分の作業ファイルを書く)
    before = {**digest(home / "PackagingTool"), **digest(share)}
    env = dict(os.environ, LOCALAPPDATA=str(home), XDG_DATA_HOME=str(home), PACKAGING_TOOL_QUIET="1")
    for k in [k for k in env if k.startswith("PACKAGING_TOOL_") and k != "PACKAGING_TOOL_QUIET"]:
        env.pop(k)
    if os.name == "nt":
        # ダブルクリックと同じ形(引用の付け方は cmd の決まりどおり。Coil-tools の check_windows と同じ)
        run = 'cmd.exe /d /s /c ""%s" --browser"' % (trial / "試しに起動.bat")
    else:
        run = [sys.executable, str(trial / "中身" / "trial.py"), "--browser"]
    with tempfile.TemporaryFile() as out:
        first = subprocess.run(run, env=env, cwd=str(trial), stdin=subprocess.DEVNULL, stdout=out,
                               stderr=subprocess.STDOUT, timeout=600)
        out.seek(0)
        data = out.read()
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        text = data.decode("cp932", "replace")
    print(f"試しに起動(戻り値 {first.returncode}):\n{text}")
    status_cmd = [sys.executable, str(trial / "中身" / "trial.py"), "--status"]
    ok = False
    for _ in range(150):
        if subprocess.run(status_cmd, env=env, capture_output=True, timeout=30).returncode == 0:
            ok = True
            break
        time.sleep(2)
    print("[OK]" if ok else "[NG]", "写しで起動して使えるようになった")
    stop = subprocess.run([sys.executable, str(trial / "中身" / "trial.py"), "--stop", "--force"],
                          env=env, capture_output=True, timeout=120)
    print("[OK]" if stop.returncode == 0 else "[NG]", "止めた", stop.returncode)
    after = {**digest(home / "PackagingTool"), **digest(share)}
    same = before == after
    print("[OK]" if same else "[NG]", "元の設定と共有のファイルは変わっていない")
    conf = trial / "試し用データ" / "手元の写し" / "PackagingTool" / "data" / "user_config.json"
    if not conf.is_file():
        print("[NG] 写しの設定がありません:", conf)
        return 1
    copied = json.loads((trial / "試し用データ" / "手元の写し" / "PackagingTool" / "data" / "user_config.json")
                        .read_text(encoding="utf-8"))
    inside = all(str(trial / "試し用データ") in str(copied[k])
                 for k in ("master_db_dir", "lot_db_dir", "export_dir", "order_csv_dir", "log_dir"))
    print("[OK]" if inside else "[NG]", "写しの設定の置き場所は全部「試し用データ」の中", copied)
    good = ok and stop.returncode == 0 and same and inside
    print("結果:", "OK" if good else "NG")
    return 0 if good else 1


if __name__ == "__main__":
    sys.exit(main())
