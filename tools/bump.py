#!/usr/bin/env python3
"""版を上げる(開発用)。`python tools/bump.py 4.10.5 "見出し" < 変更履歴の本文`"""
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def sub(name: str, pattern: str, new: str) -> None:
    p = ROOT / name
    text = p.read_text(encoding="utf-8")
    out, n = re.subn(pattern, new, text, count=1)
    if n != 1:
        raise SystemExit(f"{name}: 版の書いてある所が見つかりません")
    p.write_text(out, encoding="utf-8", newline="\n")


def main() -> int:
    version, title = sys.argv[1], sys.argv[2]
    body = sys.stdin.read().strip()
    sub("config/app.json", r'"version": "[\d.]+"', f'"version": "{version}"')
    sub("src-tauri/tauri.conf.json", r'"version": "[\d.]+"', f'"version": "{version}"')
    sub("README.md", r"VER[\d.]+", f"VER{version}")
    sub("src-tauri/Cargo.toml", r'(?m)^version = "[\d.]+"', f'version = "{version}"')
    sub("src-tauri/Cargo.lock", r'(name = "packaging-tool-desktop"\nversion = )"[\d.]+"', rf'\g<1>"{version}"')
    sub("docs/変更履歴.md", r"<!-- 目次ここまで -->\n\n", f"<!-- 目次ここまで -->\n\n## VER{version}\n\n### {title}\n\n{body}\n\n".replace("\\", "\\\\"))
    subprocess.run([sys.executable, str(ROOT / "scripts" / "make_changelog_index.py")], check=True, stdout=subprocess.DEVNULL)
    print(version)
    return 0


if __name__ == "__main__":
    sys.exit(main())
