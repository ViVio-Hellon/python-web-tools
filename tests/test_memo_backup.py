"""メモの未送信の変更の控え・画面の覚え(VER4.9.10。照合報告 3・5 の案A・案B)

守りたいこと:
- 控えは手元のフォルダに、書いてから入れ替える形で書く(途中で止まっても、前か新しいかのどちらかが残る)
- シートを開くと控えが一緒に返る(ポートが変わってブラウザの控えが読めなくても戻せる)
- ブラウザに残っていた控えを移す。手元にもうある控えは上書きしない
- 画面の覚えは決めたキーだけ預かり、移しでは手元にある値を上書きしない
"""
from __future__ import annotations

import json
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from packaging_tool import client_store, db, memo_backup
from tests import _web


class BackupFileTests(unittest.TestCase):
    def setUp(self) -> None:
        self.dir = Path(tempfile.mkdtemp())
        patcher = mock.patch.object(memo_backup, "folder", lambda: self.dir)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_書いて読めて_空なら消える(self) -> None:
        ops = [{"op": "cells", "cells": [{"r": 0, "c": 0, "v": "あ"}]}]
        memo_backup.write(3, 5, ops, 100)
        self.assertEqual(memo_backup.read(3), {"rev": 5, "ops": ops, "at": 100})
        self.assertEqual([p.name for p in self.dir.iterdir()], ["3.json"])   # 一時ファイルは残らない
        memo_backup.write(3, 5, [])
        self.assertIsNone(memo_backup.read(3))

    def test_壊れたファイルは読まないが消さない(self) -> None:
        (self.dir / "4.json").write_text("{壊れ", encoding="utf-8")
        self.assertIsNone(memo_backup.read(4))
        self.assertTrue((self.dir / "4.json").exists())

    def test_シートIDでないものは断る(self) -> None:
        with self.assertRaises(ValueError):
            memo_backup.write("../x", 1, [{"op": "size"}])

    def test_移しは手元の控えを上書きしない(self) -> None:
        memo_backup.write(1, 9, [{"op": "size", "rows": 10}], 500)
        moved = memo_backup.import_missing({
            "1": json.dumps({"rev": 1, "ops": [{"op": "size", "rows": 99}]}),
            "2": json.dumps({"rev": 2, "ops": [{"op": "size", "rows": 50}], "at": 7}),
            "3": json.dumps({"rev": 2, "ops": []}),
        })
        self.assertEqual(moved, 1)
        self.assertEqual(memo_backup.read(1)["rev"], 9)
        self.assertEqual(memo_backup.read(2)["ops"][0]["rows"], 50)
        self.assertIsNone(memo_backup.read(3))


class BackupWebTests(unittest.TestCase):
    def setUp(self) -> None:
        from app.routes import memo as routes
        self.conn = _web.bind_db(self, routes)
        self.client = _web.make_client()
        self.dir = Path(tempfile.mkdtemp())
        patcher = mock.patch.object(memo_backup, "folder", lambda: self.dir)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.sid = self.client.get("/api/memo/sheets", headers=_web.auth()).get_json()["sheets"][0]["id"]

    def test_控えを送るとシートを開いたときに返る(self) -> None:
        """ポートが変わってブラウザの控えが読めなくなっても、手元の控えで戻せる。"""
        ops = [{"op": "cells", "cells": [{"r": 1, "c": 1, "v": "途中"}]}]
        res = self.client.post(f"/api/memo/sheets/{self.sid}/backup", json={"rev": 1, "ops": ops, "at": 5},
                               headers=_web.auth())
        self.assertEqual(res.status_code, 200)
        got = self.client.get(f"/api/memo/sheets/{self.sid}", headers=_web.auth()).get_json()
        self.assertEqual(got["backup"]["ops"], ops)
        self.client.post(f"/api/memo/sheets/{self.sid}/backup", json={"rev": 1, "ops": []}, headers=_web.auth())
        got = self.client.get(f"/api/memo/sheets/{self.sid}", headers=_web.auth()).get_json()
        self.assertIsNone(got["backup"])

    def test_閉じる瞬間の送り方_本文がJSONの文字列でも受ける(self) -> None:
        """sendBeacon は Content-Type を自由に付けられないことがある。"""
        body = json.dumps({"rev": 1, "ops": [{"op": "size", "rows": 3}]})
        res = self.client.post(f"/api/memo/sheets/{self.sid}/backup?t={_web.TOKEN}", data=body,
                               content_type="text/plain")
        self.assertEqual(res.status_code, 200)
        self.assertEqual(memo_backup.read(self.sid)["ops"][0]["rows"], 3)

    def test_ブラウザの控えを移す(self) -> None:
        res = self.client.post("/api/memo/backup/import", headers=_web.auth(),
                               json={"items": {str(self.sid): json.dumps({"rev": 1, "ops": [{"op": "size"}]})}})
        self.assertEqual(res.get_json()["moved"], 1)

    def test_トークンが無ければ書かない(self) -> None:
        res = self.client.post(f"/api/memo/sheets/{self.sid}/backup", json={"rev": 1, "ops": [{"op": "size"}]})
        self.assertIn(res.status_code, (401, 403))
        self.assertIsNone(memo_backup.read(self.sid))


class ClientStoreTests(unittest.TestCase):
    def setUp(self) -> None:
        self.conn = sqlite3.connect(":memory:")
        db.apply_schema(self.conn)

    def tearDown(self) -> None:
        self.conn.close()

    def test_決めたキーだけ預かる(self) -> None:
        client_store.apply(self.conn, {"pt.draft.a": "1", "memo.print": "{}", "ほかの": "x"})
        self.assertEqual(client_store.all_values(self.conn), {"pt.draft.a": "1", "memo.print": "{}"})

    def test_移しは手元の値を上書きしない(self) -> None:
        client_store.apply(self.conn, {"lotPlans.folded": "1"})
        client_store.apply(self.conn, {"lotPlans.folded": "0", "warehouse:cutSeen": "{}"}, only_missing=True)
        self.assertEqual(client_store.all_values(self.conn),
                         {"lotPlans.folded": "1", "warehouse:cutSeen": "{}"})

    def test_消せる(self) -> None:
        client_store.apply(self.conn, {"memo.lastSheet": "3"})
        client_store.apply(self.conn, {}, ["memo.lastSheet"])
        self.assertEqual(client_store.all_values(self.conn), {})


class ClientStoreWebTests(unittest.TestCase):
    def setUp(self) -> None:
        from app.routes import settings as routes
        self.conn = _web.bind_db(self, routes)
        self.client = _web.make_client()

    def test_画面に覚えが入り_書ける(self) -> None:
        res = self.client.post("/api/client-store", json={"set": {"memo.lastSheet": "7"}}, headers=_web.auth())
        self.assertEqual(res.status_code, 200)
        self.assertEqual(client_store.all_values(self.conn), {"memo.lastSheet": "7"})
        with mock.patch.object(client_store, "all_values", lambda conn: {"memo.lastSheet": "7"}):
            html = self.client.get("/settings", headers=_web.auth()).get_data(as_text=True)
        self.assertIn('store: {"memo.lastSheet": "7"}', html)


if __name__ == "__main__":
    unittest.main()
