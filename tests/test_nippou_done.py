"""日報から予定ロットを作業済みにする(VER4.9.8)。日報の表は日報管理ツール(all-tools)と同じ形で作る。"""
from __future__ import annotations

import sqlite3
import sys
import tempfile
import unittest
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from packaging_tool import db, lot_plans, nippou_done  # noqa: E402

DETAIL_COLS = ["報告日", "ライン", "直", "頁", "行番号", "LOT", "KZ", "KH", "SZ", "SH", "MAI"]


def make_nippou(path: Path, pages: list[tuple]) -> None:
    """pages: (ライン, 報告日, 直, 頁, [(LOT, KZ, SZ, MAI), ...], テスト)"""
    conn = sqlite3.connect(path)
    for line, day, shift, page, rows, test in pages:
        conn.execute(f'CREATE TABLE IF NOT EXISTS "T_日報ヘッダー_{line}" (報告日, ライン, 直, 頁, 担当者, テスト)')
        conn.execute(f'CREATE TABLE IF NOT EXISTS "T_日報明細_{line}" ({", ".join(DETAIL_COLS)})')
        conn.execute(f'INSERT INTO "T_日報ヘッダー_{line}" VALUES (?,?,?,?,?,?)',
                     (day, line, shift, page, "試験", "1" if test else None))
        for i, (lot, kz, sz, mai) in enumerate(rows, start=1):
            conn.execute(f'INSERT INTO "T_日報明細_{line}" VALUES (?,?,?,?,?,?,?,?,?,?,?)',
                         (day, line, shift, page, i, lot, kz, "00", sz, "30", mai))
    conn.commit()
    conn.close()


class NippouDoneTests(unittest.TestCase):
    NOW = datetime(2026, 12, 3, 15, 0, 0)

    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.path = self.dir / "日報データ.sqlite3"
        self.conn = sqlite3.connect(":memory:")
        self.conn.row_factory = sqlite3.Row
        db.apply_schema(self.conn)
        lot_plans.ensure_tables(self.conn) if hasattr(lot_plans, "ensure_tables") else None

    def tearDown(self):
        self.conn.close()

    def plan(self, lot, line="L-1"):
        lot_plans.send(self.conn, lot, line, terminal="PC1", sender="長")
        self.conn.execute("UPDATE 予定ロット SET 送った日時 = '2026-12-03 08:00:00' WHERE LotNo = ?", (lot,))
        self.conn.commit()

    def state(self, lot):
        now = lot_plans.current(self.conn, lot)
        if now is not None:
            return now.state
        return lot_plans.DONE if lot_plans.last_done(self.conn, lot) is not None else None

    def run_check(self, lines=("L-1",)):
        return nippou_done.check(self.conn, lines=lines, path=self.path, terminal="PC1", now=self.NOW)

    def test_後に別のロットが入っていれば作業済み(self):
        make_nippou(self.path, [("L-1", "2026-12-03", "1直", 1,
                                 [("LOTA001", "8", "9", "100"), ("LOTB002", "9", "10", "50")], False)])
        self.plan("LOTA001")
        self.plan("LOTB002")
        got = self.run_check()
        self.assertEqual(self.state("LOTA001"), lot_plans.DONE)
        self.assertEqual(self.state("LOTB002"), lot_plans.PLANNED)   # 後ろに何も無い
        self.assertEqual([d["lot"] for d in got.done], ["LOTA001"])

    def test_直と頁をまたいでも入力の順で見る(self):
        make_nippou(self.path, [("L-1", "2026-12-03", "2直", 1, [("LOTB002", "16", "17", "5")], False),
                                ("L-1", "2026-12-03", "1直", 2, [("LOTA001", "8", "9", "5")], False)])
        self.plan("LOTA001")
        self.run_check()
        self.assertEqual(self.state("LOTA001"), lot_plans.DONE)

    def test_ロットを打っただけの行は作業したことにしない(self):
        make_nippou(self.path, [("L-1", "2026-12-03", "1直", 1, [("LOTA001", "", "", ""), ("LOTB002", "9", "", "")], False)])
        self.plan("LOTA001")
        self.run_check()
        self.assertEqual(self.state("LOTA001"), lot_plans.PLANNED)

    def test_予定より前の日報は見ない(self):
        make_nippou(self.path, [("L-1", "2026-11-20", "1直", 1, [("LOTA001", "8", "9", "5"), ("LOTZ999", "9", "10", "5")], False)])
        self.plan("LOTA001")
        self.run_check()
        self.assertEqual(self.state("LOTA001"), lot_plans.PLANNED)

    def test_テストのページは見ない(self):
        make_nippou(self.path, [("L-1", "2026-12-03", "1直", 1, [("LOTA001", "8", "9", "5"), ("LOTB002", "9", "10", "5")], True)])
        self.plan("LOTA001")
        self.run_check()
        self.assertEqual(self.state("LOTA001"), lot_plans.PLANNED)

    def test_作業者が作業済みにしていればそのまま(self):
        make_nippou(self.path, [("L-1", "2026-12-03", "1直", 1, [("LOTA001", "8", "9", "5"), ("LOTB002", "9", "10", "5")], False)])
        self.plan("LOTA001")
        pid = lot_plans.current(self.conn, "LOTA001").plan_id
        lot_plans.finish(self.conn, pid, lines=["L-1"], terminal="PC2", sender="作業者")
        got = self.run_check()
        self.assertEqual(got.done, [])
        rows = self.conn.execute("SELECT 送った人 FROM 予定ロット WHERE LotNo = 'LOTA001' AND 状態 = ?",
                                 (lot_plans.DONE,)).fetchall()
        self.assertEqual([r[0] for r in rows], ["作業者"])

    def test_ほかのラインの日報では決めない(self):
        make_nippou(self.path, [("HVC", "2026-12-03", "1直", 1, [("LOTA001", "8", "9", "5"), ("LOTB002", "9", "10", "5")], False)])
        self.plan("LOTA001", "L-1")
        self.run_check()
        self.assertEqual(self.state("LOTA001"), lot_plans.PLANNED)

    def test_この端末のライン以外の予定は触らない(self):
        make_nippou(self.path, [("HVC", "2026-12-03", "1直", 1, [("LOTA001", "8", "9", "5"), ("LOTB002", "9", "10", "5")], False)])
        self.plan("LOTA001", "HVC")
        self.run_check(lines=("L-1",))
        self.assertEqual(self.state("LOTA001"), lot_plans.PLANNED)

    def test_置き場所にファイルが無ければ理由を言う(self):
        got = nippou_done.check(self.conn, lines=("L-1",), path=None, terminal="PC1", now=self.NOW)
        self.assertFalse(got.ok)
        self.assertTrue(got.why)

    def test_フォルダを渡せば日報データを探す(self):
        make_nippou(self.path, [])
        self.assertEqual(nippou_done.find_file(self.dir), self.path)


if __name__ == "__main__":
    unittest.main()
