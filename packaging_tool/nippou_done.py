"""日報から予定ロットを自動で作業済みにする(VER4.9.8)

現場の声:「all-tools で日報を生成している。ライン毎に日報があるので、本ツールで作業予定ラインに設定した LOT が
作業済みになったら自動で作業済みにする仕組みを作ってください。日報で作業済みになったと判断するフラグは決まって
いません。

    LOTA 開始終了 枚数
    LOTB 開始終了 枚数

となっていれば LOTA は終わっているだろう、というぐらいの扱いです(LOTB が LOTA の後に入力されているので)。
作業者が作業済みにしていればスルー、残っていれば作業済みに、7日過ぎれば今まで通り消してください」

【読むもの】
日報管理ツール(all-tools `tools/nippou`)が「共有へ保存」で書く共有の **日報データ.sqlite3**(旧名 日報管理.sqlite3)。
置き場所は設定の「日報データの置き場所」(`config.nippou_db_dir`。ファイルの1つ上の階層 = 日報管理ツールの
「共有の日報データの置き場所」と同じフォルダ)。ラインごとの明細の表 `T_日報明細_<ライン>`(ラインは正規の呼び名。
L-1・LVC・HVC・機側・NS1・AIM・トット・バランサー)の
    報告日・直・頁(前の版は ページ)・行番号・LOT・KZ/KH(開始 時/分)・SZ/SH(終了 時/分)・MAI(枚数)
を読む。**読むだけ**(手元へ写して読む `source_db`。共有のファイルを握らない)。テストの印(見出しの表の「テスト」)
の付いたページは見ない。

【作業済みとみなす】
明細を **入力の順**(報告日 → 直 → 頁 → 行番号)に並べ、予定ロットの行(開始・終了・枚数のどれかが入っている)より
**後に、別のロットの行がある**なら、その予定ロットは終わったとみなす。予定を入れた日より前の日報は見ない
(同じロットNOの昔の行で決めない。1日だけ前まで見る ── 夜勤の日付のずれ)。

【書き方】
予定ロットに「作業済み」の行を足す(作業者が押すのと同じ。`lot_plans.finish_auto`)。送った人は「日報(自動)」。
作業者がもう作業済みにしていれば何もしない。7日を過ぎた予定は今まで通り出なくなる(`lot_plans.LIST_DAYS`)。

【いつ見るか】
予定ロットの欄を読み直すとき(`/api/lot/plans`)、`INTERVAL_SEC` 秒に1回だけ、裏で。日報が読めなくても
予定ロットの欄はいつもどおり出る(読めない理由は設定画面の「日報から作業済み」に出す)。
**見るのはこの端末のライン**(作業長・Administrator はすべてのライン)の予定だけ ── 作業者が押すのと同じ範囲。
"""
from __future__ import annotations

import re
import sqlite3
import threading
import time
import unicodedata
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from pathlib import Path
from typing import Any, Iterable, Optional

from . import config
from .logging_utils import get_logger

log = get_logger("nippou_done")

FILE_NAMES = ("日報データ.sqlite3", "日報管理.sqlite3")
DETAIL_TABLE = "T_日報明細_{line}"
HEADER_TABLE = "T_日報ヘッダー_{line}"
PAGE_COLUMNS = ("頁", "ページ")
TEST_COLUMN = "テスト"
SENDER = "日報(自動)"
INTERVAL_SEC = 300
# 予定を入れた日の何日前の日報から見るか(夜勤は前の日の報告日になることがある)
LOOKBACK_DAYS = 1


@dataclass
class Row:
    key: tuple
    lot: str
    worked: bool
    where: str


@dataclass
class Outcome:
    """1回見た結果(設定画面に出す)。"""

    ok: bool = True
    why: str = ""
    at: str = ""
    path: str = ""
    checked: int = 0
    done: list = field(default_factory=list)      # [{lot, line, after, where}]
    notes: list = field(default_factory=list)

    def to_dict(self) -> dict[str, Any]:
        return {"ok": self.ok, "why": self.why, "at": self.at, "path": self.path, "checked": self.checked,
                "done": self.done, "notes": self.notes}


_last = Outcome(ok=True, why="まだ見ていません")
_lock = threading.Lock()
_next_at = 0.0


def last_outcome() -> Outcome:
    return _last


def remember(outcome: Outcome) -> None:
    """「いま見る」の結果も最後の結果として覚える(設定画面に出す)。"""
    global _last
    _last = outcome


def norm_lot(text: Any) -> str:
    return unicodedata.normalize("NFKC", "" if text is None else str(text)).strip().upper()


def find_file(folder: Optional[Path] = None) -> Optional[Path]:
    """日報データのファイル。置き場所が無い・ファイルが無ければ None。"""
    folder = folder if folder is not None else config.nippou_db_dir()
    if folder is None:
        return None
    folder = Path(folder)
    if folder.is_file():
        return folder                 # ファイルまで書いてあっても読む
    for name in FILE_NAMES:
        candidate = folder / name
        if candidate.is_file():
            return candidate
    return None


def _num(text: Any) -> int:
    digits = re.sub(r"\D", "", unicodedata.normalize("NFKC", str(text or "")))
    return int(digits) if digits else 0


def _date(text: Any) -> str:
    """'2026/12/03' '2026-12-03 00:00:00' → '2026-12-03'。"""
    raw = unicodedata.normalize("NFKC", str(text or "")).strip().replace("/", "-")
    m = re.match(r"(\d{4})-(\d{1,2})-(\d{1,2})", raw)
    return f"{m.group(1)}-{int(m.group(2)):02d}-{int(m.group(3)):02d}" if m else raw[:10]


def _filled(*values: Any) -> bool:
    return any(str(v or "").strip() for v in values)


def read_rows(path: Path, line: str, since: str) -> list[Row]:
    """そのラインの明細(入力の順)。表が無ければ空。読めなければ `source_db.SourceError`。"""
    from . import source_db
    detail = DETAIL_TABLE.format(line=line)
    cols = source_db.columns(path, detail, strict=True)
    if not cols:
        return []
    page = next((c for c in PAGE_COLUMNS if c in cols), None)
    if page is None or "LOT" not in cols:
        return []
    q = source_db.quote_identifier
    wanted = ["報告日", "直", page, "行番号", "LOT", "KZ", "KH", "SZ", "SH", "MAI"]
    select = ", ".join(q(c) if c in cols else f"'' AS {q(c)}" for c in wanted)
    rows = source_db.read_query(path, f"SELECT {select} FROM {q(detail)}")
    tests = _test_pages(path, line)
    out = []
    for r in rows:
        day = _date(r["報告日"])
        if day < since:
            continue
        key = (day, _num(r["直"]), _num(r[page]), _num(r["行番号"]))
        if (day, str(r["直"]), _num(r[page])) in tests:
            continue
        lot = norm_lot(r["LOT"])
        if not lot:
            continue
        out.append(Row(key=key, lot=lot, worked=_filled(r["KZ"], r["SZ"], r["MAI"]),
                       where=f"{day} {r['直']} {_num(r[page])}頁 {_num(r['行番号'])}行"))
    out.sort(key=lambda x: x.key)
    return out


def _test_pages(path: Path, line: str) -> set:
    """テストの印の付いたページ(報告日, 直, 頁)。列が無ければ空。"""
    from . import source_db
    header = HEADER_TABLE.format(line=line)
    try:
        cols = source_db.columns(path, header)
        page = next((c for c in PAGE_COLUMNS if c in cols), None)
        if TEST_COLUMN not in cols or page is None:
            return set()
        q = source_db.quote_identifier
        rows = source_db.read_query(path, f"SELECT 報告日, 直, {q(page)} AS p FROM {q(header)} "
                                          f"WHERE COALESCE({q(TEST_COLUMN)}, '') <> ''")
    except source_db.SourceError:
        return set()
    return {(_date(r["報告日"]), str(r["直"]), _num(r["p"])) for r in rows}


def finished_after(rows: list[Row], lot: str) -> Optional[tuple[Row, Row]]:
    """`lot` の作業した行より後に、別のロットの行があれば (その lot の最後の行, 後の行)。無ければ None。"""
    target = norm_lot(lot)
    mine = [i for i, r in enumerate(rows) if r.lot == target]
    if not mine or not any(rows[i].worked for i in mine):
        return None
    last = mine[-1]
    after = next((r for r in rows[last + 1:] if r.lot != target), None)
    return (rows[last], after) if after is not None else None


def check(conn: sqlite3.Connection, *, lines: Iterable[str], path: Optional[Path] = None,
          terminal: str = "", now: Optional[datetime] = None) -> Outcome:
    """この端末のラインの予定ロットを日報と突き合わせ、終わったものを作業済みにする。"""
    from . import lot_plans, source_db
    now = now or datetime.now()
    out = Outcome(at=now.strftime("%Y-%m-%d %H:%M:%S"))
    path = path if path is not None else find_file()
    if path is None:
        folder = config.nippou_db_dir()
        out.ok = False
        out.why = ("日報データの置き場所が決めてありません(設定の「取り込み元」)。" if folder is None
                   else f"{folder} に {' / '.join(FILE_NAMES)} がありません。")
        return out
    out.path = str(path)
    from . import shell_events
    if shell_events.asking("業3") and shell_events.asking("業11"):
        # 突き合わせと作業済みの書き込みは外枠(予定ロットの表に書く所は1か所)
        got = shell_events.ask("nippou_check", conn=conn, path=str(path), lines=[str(n) for n in lines if n],
                               terminal=terminal or "", now=out.at, wait=600.0)
        return Outcome(**{k: got[k] for k in ("ok", "why", "at", "path", "checked", "done", "notes")})
    plans = lot_plans.for_lines(conn, lines, now=now)
    out.checked = len(plans)
    by_line: dict[str, list] = {}
    for plan in plans:
        by_line.setdefault(plan.line, []).append(plan)
    for line, items in by_line.items():
        since_dt = min(datetime.strptime(p.sent_at[:10], "%Y-%m-%d") for p in items if p.sent_at[:10]) \
            if any(p.sent_at[:10] for p in items) else now
        since = (since_dt - timedelta(days=LOOKBACK_DAYS)).strftime("%Y-%m-%d")
        try:
            rows = read_rows(path, line, since)
        except source_db.SourceError as exc:
            out.ok = False
            out.notes.append(f"{line}: 日報を読めません({exc})")
            continue
        for plan in items:
            plan_day = (datetime.strptime(plan.sent_at[:10], "%Y-%m-%d") - timedelta(days=LOOKBACK_DAYS)
                        ).strftime("%Y-%m-%d") if plan.sent_at[:10] else since
            hit = finished_after([r for r in rows if r.key[0] >= plan_day], plan.lot_no)
            if hit is None:
                continue
            mine, after = hit
            got = lot_plans.finish_auto(conn, plan.plan_id, terminal=terminal, sender=SENDER,
                                        note=f"日報: {mine.where} のあとに {after.lot}({after.where})")
            if got.ok and got.changed:
                out.done.append({"lot": plan.lot_no, "line": line, "after": after.lot, "where": after.where})
    if out.done:
        log.info("日報から作業済みにしました: %s", ", ".join(f"{d['lot']}({d['line']})" for d in out.done))
    return out


def run_if_due(*, force: bool = False, now: Optional[float] = None) -> bool:
    """`INTERVAL_SEC` 秒に1回、裏で見る。始めたら True。日報の置き場所が無ければ何もしない。"""
    global _next_at
    if config.nippou_db_dir() is None:
        return False
    moment = time.monotonic() if now is None else now
    with _lock:
        if not force and moment < _next_at:
            return False
        _next_at = moment + INTERVAL_SEC
    threading.Thread(target=_run, name="nippou_done", daemon=True).start()
    return True


def _run() -> None:
    global _last
    from . import access_control, data_sync, db
    from .line_names import OFFICIAL
    from .warehouse_service import this_terminal
    try:
        with db.connect() as conn:
            state = access_control.line_state(conn, access_control.current_identity())
            # 作業長(Administrator を含む)はどのラインの予定も作業済みにできる(`lot_plans.finish` と同じ)
            lines = list(OFFICIAL) if state.leader else list(state.lines)
            _last = check(conn, lines=lines, terminal=this_terminal())
        if _last.done:
            # 作業済みの行は共有へ書き戻す(ほかの端末の予定欄からも消える。作業者が押したときと同じ)
            data_sync.write_back_in_background()
    except Exception as exc:  # noqa: BLE001 - 裏の仕事。落ちても予定ロットの欄は出す
        log.exception("日報の突き合わせで落ちました")
        _last = Outcome(ok=False, why=f"日報の突き合わせで落ちました: {exc}",
                        at=datetime.now().strftime("%Y-%m-%d %H:%M:%S"))
