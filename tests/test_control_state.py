"""止めてよいかの判定(VER4.10.0。`packaging_tool/control_state.py`。照合報告 8・9 の決め)

- ふつうの --stop: 保存していない変更・処理中なら 3(画面に確認の窓は出さない)
- --force: 止める
- 管理者以外停止モード中: ふつうの --stop は 3 で断る。--force は控えを残してから止め、残せなければ 1
"""
from __future__ import annotations

import unittest
from unittest import mock

from packaging_tool import control_state as cs
from packaging_tool import remote_stop, stop_keep


class DecideTests(unittest.TestCase):
    def setUp(self) -> None:
        for name, value in (("_unsaved", {}), ("_busy", []), ("admin_stop", False)):
            patcher = mock.patch.object(cs, name, (lambda v: (lambda: v))(value))
            patcher.start()
            self.addCleanup(patcher.stop)
        patcher = mock.patch.object(remote_stop, "stop_bat_refusal", lambda: None)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_何も無ければ止める(self) -> None:
        self.assertEqual(cs.decide(False)[0], cs.STOP)

    def test_保存していない変更があれば3で名前を返す(self) -> None:
        with mock.patch.object(cs, "_unsaved", lambda: {"layout": "配置図"}):
            code, why = cs.decide(False)
            self.assertEqual(code, cs.REFUSE)
            self.assertIn("配置図", why)
            self.assertEqual(cs.decide(True)[0], cs.STOP, "--force は止める")

    def test_処理中なら3(self) -> None:
        with mock.patch.object(cs, "_busy", lambda: ["自動取り込み"]):
            self.assertEqual(cs.decide(False), (cs.REFUSE, "処理中です: 自動取り込み"))

    def test_管理者以外停止中はふつうの停止を3で断り理由は1行(self) -> None:
        with mock.patch.object(remote_stop, "stop_bat_refusal", lambda: "管理者以外停止モード中です\n詳しく"):
            code, why = cs.decide(False)
        self.assertEqual(code, cs.REFUSE)
        self.assertNotIn("\n", why)

    def test_管理者以外停止中の強制は控えを残してから止める(self) -> None:
        with mock.patch.object(cs, "admin_stop", lambda: True), \
                mock.patch.object(cs, "_unsaved", lambda: {"layout": "配置図"}), \
                mock.patch.object(stop_keep, "save_unsaved", lambda: ["配置図"]):
            code, why = cs.decide(True)
        self.assertEqual(code, cs.STOP)
        self.assertIn("控えに残して", why)

    def test_管理者以外停止中に控えを残せなければ止めずに1(self) -> None:
        with mock.patch.object(cs, "admin_stop", lambda: True), \
                mock.patch.object(cs, "_unsaved", lambda: {"layout": "配置図"}), \
                mock.patch.object(stop_keep, "save_unsaved", lambda: []):
            code, why = cs.decide(True)
        self.assertEqual(code, cs.FAIL)
        self.assertIn("控えを残せない", why)


if __name__ == "__main__":
    unittest.main()


class VersionNoticeTests(unittest.TestCase):
    def test_一度だけ知らせる(self) -> None:
        import tempfile
        from pathlib import Path

        from packaging_tool import app_config, version_notice
        folder = Path(tempfile.mkdtemp())
        with mock.patch.object(app_config, "local_dir", lambda name: folder):
            remote_stop.take_notes()
            self.assertTrue(version_notice.tell_once())
            self.assertFalse(version_notice.tell_once())
            notes = remote_stop.take_notes()
        self.assertEqual(len(notes), 1)
        self.assertIn("メモを開く", notes[0])
