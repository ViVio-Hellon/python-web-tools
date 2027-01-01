"""外枠に頼んで答えを待つ口(`shell_events.ask`)"""
import threading
import unittest

from packaging_tool import rust_switch, shell_events as se, work_status


class AskTests(unittest.TestCase):
    def setUp(self) -> None:
        self.sent = []
        self.addCleanup(se.set_sender, None)

    def shell(self, *replies):
        """頼まれたら、別のスレッドで順に知らせ・答えを返す外枠のまね。"""
        def sender(event, **f):
            self.sent.append((event, f))
            number = f["ask"]

            def run():
                for kind, body in replies:
                    (se.told if kind == "tell" else se.answered)(number, body)
            threading.Thread(target=run).start()
        se.set_sender(sender)

    def test_進み具合は頼んだスレッドで受けて_答えと記録を返す(self) -> None:
        self.shell(("tell", {"pct": 5, "message": "読み込み中", "ok": True}), ("tell", {"step": "段", "done": 1, "total": 3}),
                   ("answer", {"x": 1, "_log": [{"note": "log", "name": "packaging_tool.試し", "level": "WARNING", "message": "外枠から 100%"}]}))
        got = []
        me = threading.get_ident()
        with self.assertLogs("packaging_tool.試し", "WARNING") as logs, work_status.work("仕事"):
            answer = se.ask("仕事", wait=5, progress=lambda p, m, ok=True: got.append((p, m, ok, threading.get_ident() == me)), a=2)
            step = work_status._local.current.step
        self.assertEqual(answer["x"], 1)
        self.assertEqual(got, [(5, "読み込み中", True, True)])
        self.assertEqual(step, "段")
        self.assertIn("外枠から 100%", logs.output[0])
        self.assertEqual(self.sent[0][1]["body"], {"a": 2})

    def test_できなければ例外_閉じたらShellGone(self) -> None:
        self.shell(("answer", {"error": "書けません"}))
        with self.assertRaisesRegex(RuntimeError, "書けません"):
            se.ask("仕事", wait=5)
        self.shell(("answer", None))
        with self.assertRaises(se.ShellGone):
            se.ask("仕事", wait=5)
        se.set_sender(lambda *a, **k: None)
        with self.assertRaises(se.ShellGone):
            se.ask("仕事", wait=0.05)
        se.set_sender(None)
        self.assertFalse(se.asking("業8"))
        with self.assertRaises(se.ShellGone):
            se.ask("仕事", wait=1)
        self.assertEqual(se._answers, {})
        self.assertTrue(rust_switch.rust_on("業8"))


if __name__ == "__main__":
    unittest.main()
