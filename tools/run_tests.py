#!/usr/bin/env python3
"""Python の試験を、別々のプロセスに分けて同時に流す(開発用。1つずつ別の一時フォルダになる)。

    python tools/run_tests.py [-j 4] [pytest に渡すもの…]
"""
from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# ほかの試験と同時に流さない(本物の PowerShell を、製品と同じ15秒の期限で動かす。重いと期限に間に合わない)
ALONE = ("test_boot_failure_stop.py",)


def main() -> int:
    args = sys.argv[1:]
    n = os.cpu_count() or 4
    if "-j" in args:
        i = args.index("-j")
        n = int(args[i + 1])
        del args[i:i + 2]
    every = list((ROOT / "tests").glob("test_*.py"))
    alone = [str(f) for f in every if f.name in ALONE]
    files = sorted((f for f in every if f.name not in ALONE), key=lambda p: -p.stat().st_size)
    groups: list[list[str]] = [[] for _ in range(n)]
    sizes = [0] * n
    for f in files:                                # 大きい順に、いちばん軽い組へ
        i = sizes.index(min(sizes))
        groups[i].append(str(f))
        sizes[i] += f.stat().st_size

    def launch(g: list[str]) -> subprocess.Popen:
        # 一時フォルダも組ごとに分ける(古い写しの掃除を見る試験が、ほかの組の物まで消してしまう)
        here = tempfile.mkdtemp(dir=home.name)
        env = dict(os.environ, TMPDIR=here, TEMP=here, TMP=here)
        return subprocess.Popen([sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", *args, *g], cwd=ROOT, env=env,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")

    home = tempfile.TemporaryDirectory(prefix="pt_tests_", ignore_cleanup_errors=True)
    running = [launch(g) for g in groups if g]
    bad = 0
    for p in [*running, None]:
        if p is None:                              # みんな終わってから
            if not alone:
                break
            p = launch(alone)
        out = p.communicate()[0]
        lines = out.strip().splitlines()
        if p.returncode not in (0, 5):
            bad += 1
            print("\n".join(x for x in lines if x.startswith(("FAILED", "ERROR", "E  "))) or out[-3000:])
        print(lines[-1] if lines else "(何も出ない)")
    print("結果: OK" if not bad else f"結果: NG({bad} 組)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
