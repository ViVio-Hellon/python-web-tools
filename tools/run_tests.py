#!/usr/bin/env python3
"""Python の試験を、別々のプロセスに分けて同時に流す(開発用。1つずつ別の一時フォルダになる)。

    python tools/run_tests.py [-j 4] [pytest に渡すもの…]
"""
from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main() -> int:
    args = sys.argv[1:]
    n = os.cpu_count() or 4
    if "-j" in args:
        i = args.index("-j")
        n = int(args[i + 1])
        del args[i:i + 2]
    files = sorted((ROOT / "tests").glob("test_*.py"), key=lambda p: -p.stat().st_size)
    groups: list[list[str]] = [[] for _ in range(n)]
    sizes = [0] * n
    for f in files:                                # 大きい順に、いちばん軽い組へ
        i = sizes.index(min(sizes))
        groups[i].append(str(f))
        sizes[i] += f.stat().st_size
    running = [subprocess.Popen([sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", *args, *g], cwd=ROOT,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
               for g in groups if g]
    bad = 0
    for p in running:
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
