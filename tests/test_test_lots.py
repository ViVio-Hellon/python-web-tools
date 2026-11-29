"""テストロット(保守タブ。VER4.9.6)。"""
from __future__ import annotations

import sqlite3
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from packaging_tool import db, lot_service, test_lots  # noqa: E402


class TestLotTests(unittest.TestCase):
    def setUp(self):
        self.conn = sqlite3.connect(":memory:")
        self.conn.row_factory = sqlite3.Row
        db.apply_schema(self.conn)

    def tearDown(self):
        self.conn.close()

    def test_作るとロット検索で引ける(self):
        made = test_lots.create(self.conn, "bare")
        self.assertEqual(made["lot_no"], "TST0001")
        found = lot_service.search_lot(self.conn, "TST0001")
        self.assertTrue(found.found)
        self.assertEqual(found.odr.packaging_spec, "1P0113")

    def test_外注条件のプリセットは表で書き換わる(self):
        test_lots.create(self.conn, "outsource_52s")
        self.assertEqual(lot_service.search_lot(self.conn, "TST0001").odr.packaging_spec, "1P0113")
        test_lots.create(self.conn, "outsource_75s")
        self.assertEqual(lot_service.search_lot(self.conn, "TST0002").odr.packaging_spec, "1P0122")

    def test_打った値が重なる(self):
        made = test_lots.create(self.conn, "normal", {"spec": "1P1216", "width": "1500"})
        self.assertEqual(made["values"]["spec"], "1P1216")
        self.assertEqual(made["values"]["width"], 1500.0)

    def test_数の欄が読めなければ断る(self):
        with self.assertRaises(test_lots.TestLotError):
            test_lots.create(self.conn, "normal", {"width": "abc"})

    def test_取り込みで表が入れ替わっても入れ直す(self):
        test_lots.create(self.conn, "ex")
        for table in ("仕掛ロット", "仕掛引当", "仕掛受注"):
            self.conn.execute(f"DELETE FROM {table}")
        self.assertEqual(test_lots.reapply(self.conn), 1)
        self.assertTrue(lot_service.search_lot(self.conn, "TST0001").odr.is_ex)

    def test_消すと仕掛の行も消える(self):
        test_lots.create(self.conn, "normal")
        test_lots.delete(self.conn, "tst0001")
        self.assertFalse(lot_service.search_lot(self.conn, "TST0001").found)
        self.assertEqual(test_lots.list_lots(self.conn), [])

    def test_本物のロットは消せない(self):
        with self.assertRaises(test_lots.TestLotError):
            test_lots.delete(self.conn, "H9022T0")

    def test_テストロットの見分け(self):
        self.assertTrue(test_lots.is_test_lot("TST0012"))
        self.assertFalse(test_lots.is_test_lot("H9022T0"))
        self.assertFalse(test_lots.is_test_lot("TST12"))


if __name__ == "__main__":
    unittest.main()
