#!/usr/bin/env python3
"""「試しに起動.bat」入りの一式を作る(GitHub Actions の成果物 PackagingTool-trial。VER4.10.0)

    python tools/make_trial.py --exe src-tauri/target/release/PackagingTool.exe --out trial

できるもの: <out>\\試しに起動.bat・<out>\\資材ツール\\(配る形の一式。make_dist と同じ)・<out>\\中身\\trial.py
使う人は zip を展開して「試しに起動.bat」を押すだけ。設定とデータは写しで動く(共有・実データに書かない)。
"""
from __future__ import annotations

import argparse
import shutil
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--exe", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args(argv)
    import make_dist

    out = Path(args.out).resolve()
    if out.exists() and any(out.iterdir()):
        print(f"{out} はもうあって、中身があります。別の場所を指定してください")
        return 1
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        made, _lines = make_dist.build(Path(tmp).resolve() / "dist", with_settings=False,
                                       exe=Path(args.exe).resolve())
        shutil.move(str(made), str(out / "資材ツール"))
    trial = ROOT / "tools" / "trial"
    shutil.copy2(trial / "試しに起動.bat", out)
    (out / "中身").mkdir()
    shutil.copy2(trial / "trial.py", out / "中身")
    print("作りました:", out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
