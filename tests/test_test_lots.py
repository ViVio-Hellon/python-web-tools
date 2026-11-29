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



class NoLeakTests(unittest.TestCase):
    """テストロットが保守タブの外に漏れない(VER4.9.7)。"""

    def setUp(self):
        self.conn = sqlite3.connect(":memory:")
        self.conn.row_factory = sqlite3.Row
        db.apply_schema(self.conn)
        test_lots.create(self.conn, "normal")

    def tearDown(self):
        self.conn.close()

    def test_いつものロット一覧には出ない_TSTと打てば出る(self):
        from packaging_tool import lot_query
        self.assertEqual(lot_query.count(self.conn, []), 0)
        self.assertEqual([r["ロット番号"] for r in lot_query.fetch(self.conn, [], text="tst")], ["TST0001"])

    def test_テストロットだけでは取り込み済みにしない(self):
        self.assertFalse(lot_service.has_lot_data(self.conn))

    def test_発注にできない(self):
        from packaging_tool import warehouse_service
        got = warehouse_service.create_orders(self.conn, [dict(
            lot_no="TST0001", hinmei="タイト P1 1100×2000", hatchu_code="P1", tani="台", atu="3", haba="1000",
            take="2000", hatchu_suu="1")])
        self.assertFalse(got.ok)
        self.assertIn("テストロット", got.message)
        self.assertEqual(self.conn.execute("SELECT COUNT(*) FROM 資材パレット注文管理").fetchone()[0], 0)

    def test_作業予定ラインに入れられない(self):
        from packaging_tool import lot_plans
        lot_plans.ensure_tables(self.conn) if hasattr(lot_plans, "ensure_tables") else None
        got = lot_plans.send(self.conn, "TST0001", "L-1", terminal="PC")
        self.assertFalse(got.ok)
        self.assertIn("テストロット", got.message)

    def test_切断依頼を送れない(self):
        from packaging_tool import cut_requests, printing
        got = cut_requests.send(self.conn, printing.Report(title="t"), lot_no="TST0001", summary="", terminal="PC")
        self.assertFalse(got.ok)
        self.assertIn("テストロット", got.message)


if __name__ == "__main__":
    unittest.main()
