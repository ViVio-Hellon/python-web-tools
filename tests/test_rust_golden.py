"""Rust 版の業務の処理が比べる「見本」が、いまの Python の答えと同じか(`tools/rust_golden.py`)

Python の計算を直して見本を作り直し忘れると、Rust は古い答えと比べ続けてしまう。直したら
`python tools/rust_golden.py` で作り直し、`cargo test -p pt-biz` で Rust の側も直す。
"""
import os
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


@unittest.skipIf(os.name == "nt", "見本は Linux で作る(置き場所の区切りが OS で違う)。Windows では Rust の試験が見本と比べる")
class RustGoldenTest(unittest.TestCase):
    def test_見本はいまのPythonの答えと同じ(self):
        done = subprocess.run([sys.executable, str(ROOT / "tools" / "rust_golden.py"), "--check"],
                              capture_output=True, encoding="utf-8", timeout=600,
                              env=dict(os.environ, PYTHONIOENCODING="utf-8"))
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)


if __name__ == "__main__":
    unittest.main()
