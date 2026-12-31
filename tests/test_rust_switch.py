"""区切りを Rust で答えるか Python に戻すか(`packaging_tool/rust_switch.py`)と、Python から外枠へ頼む口(`shell_events`)"""
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from packaging_tool import rust_switch, shell_events, spec_sheet


class SwitchTests(unittest.TestCase):
    def setUp(self) -> None:
        self.dir = Path(tempfile.mkdtemp())
        patcher = mock.patch.dict(os.environ, {"PACKAGING_TOOL_LOCAL_DIR": str(self.dir)})
        patcher.start()
        self.addCleanup(patcher.stop)
        (self.dir / "data").mkdir()

    def test_書いた区切りだけPythonに戻す(self) -> None:
        self.assertTrue(rust_switch.rust_on("業9"))
        rust_switch.off_file().write_text("\ufeff業9  # 試しに戻す\n# 業10\n", encoding="utf-8")
        self.assertFalse(rust_switch.rust_on("業9"))
        self.assertTrue(rust_switch.rust_on("業10"))
        rust_switch.off_file().write_text("全部\n", encoding="utf-8")
        self.assertFalse(rust_switch.rust_on("業3"))

    def test_外枠の下では包装仕様書の取り始めを外枠に頼む(self) -> None:
        sent = []
        shell_events.set_sender(lambda event, **f: sent.append((event, f)))
        self.addCleanup(shell_events.set_sender, None)
        fetcher = spec_sheet.Fetcher()
        with mock.patch.object(spec_sheet, "url_template", return_value="http://x/{no}"), \
                mock.patch.object(spec_sheet.threading, "Thread") as thread:
            self.assertTrue(fetcher.prefetch("P001"))
            thread.assert_not_called()
            self.assertEqual(sent, [("spec_prefetch", {"no": "P001"})])
            rust_switch.off_file().write_text("業9\n", encoding="utf-8")
            self.assertTrue(fetcher.prefetch("P002"))
            thread.assert_called_once()                      # Python に戻したら Python が取りに行く
        self.assertEqual(len(sent), 1)

    def test_外枠が居なければPythonが取りに行く(self) -> None:
        shell_events.set_sender(None)
        fetcher = spec_sheet.Fetcher()
        with mock.patch.object(spec_sheet, "url_template", return_value="http://x/{no}"), \
                mock.patch.object(spec_sheet.threading, "Thread") as thread:
            self.assertTrue(fetcher.prefetch("P001"))
            thread.assert_called_once()


if __name__ == "__main__":
    unittest.main()
