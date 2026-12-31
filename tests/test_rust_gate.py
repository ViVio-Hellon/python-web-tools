"""Rust へ移した道の「確かめだけ」(`app/__init__.py` の `_register_rust_gate`。docs/Rust移行台帳.md)

Rust が答える要求も、先に Python の確かめ(合言葉・譲ったタブ・権限)を通す。通れば 204 で、画面の処理はしない。
"""
import unittest

from app import RUST_GATE_HEADER
from app.routes import memo as memo_routes
from tests import _web


class RustGateTests(unittest.TestCase):
    def setUp(self) -> None:
        self.conn = _web.bind_db(self, memo_routes)
        self.client = _web.make_client("field")

    def test_確かめを通れば204で_処理はしない(self) -> None:
        r = self.client.post("/api/memo/sheets", json={"name": "作らない"},
                             headers={**_web.auth(), RUST_GATE_HEADER: "1"})
        self.assertEqual(r.status_code, 204)
        self.assertEqual(r.get_data(), b"")
        names = [row[0] for row in self.conn.execute('SELECT 名前 FROM "メモシート"')]
        self.assertNotIn("作らない", names)

    def test_合言葉が無ければ断る(self) -> None:
        r = self.client.post("/api/memo/sheets", json={}, headers={RUST_GATE_HEADER: "1"})
        self.assertEqual(r.status_code, 401)

    def test_譲ったタブからは断る(self) -> None:
        from packaging_tool import screen_lock
        screen_lock.claim("いまの画面")
        self.addCleanup(screen_lock.release, "いまの画面")
        r = self.client.post("/api/memo/sheets", json={},
                             headers={**_web.auth(), RUST_GATE_HEADER: "1", screen_lock.HEADER: "前の画面"})
        self.assertEqual(r.status_code, 409)


if __name__ == "__main__":
    unittest.main()
