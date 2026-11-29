"""テストロット(VER4.9.6)── 特殊モードの発火を確かめるための、この PC だけのロット

現場の声:「保守タブの作成。保守タブ内にはテストロット作成ができ、作ったロットで特殊モードの発火の確認が
できるようにして下さい」。

- ロット番号は `TST` + 4桁(例 TST0001)。本物のロット番号と重ならない。
- 中身は表 `テストロット` に覚え、仕掛ロット・仕掛引当・仕掛受注(手元の DB)へ入れる。仕掛台帳を
  取り込み直すと手元の表は入れ替わるので、**取り込みのあとに入れ直す**(`reapply`。`sync_import`)。
- 共有(梱包資材マスタ・仕掛台帳のファイル)には書かない。**倉庫送信・切断依頼・使用実績は断る**
  (`is_test_lot`。本物の発注・依頼・実績が混ざらないように)。帳票の印刷(画面で見るだけ)はできる。
"""
from __future__ import annotations

import json
import re
import sqlite3
from dataclasses import dataclass, field
from datetime import datetime
from typing import Any

from .logging_utils import get_logger

log = get_logger("test_lots")

TABLE = "テストロット"
PREFIX = "TST"
MAX_LOTS = 50
_LOT_RE = re.compile(rf"^{PREFIX}\d{{4}}$")

# 画面で打てる欄(キー → 見出し)。数の欄は `NUMBER_FIELDS`
FIELDS: tuple[tuple[str, str], ...] = (
    ("spec", "包装仕様NO"), ("customer", "取引先名称"), ("ex", "EX_輸出区分"),
    ("material", "製造材質"), ("temper", "製造調質"), ("yoto", "用途コード"),
    ("thickness", "製造板厚"), ("width", "製造板幅"), ("length", "製造板丈"),
    ("order_thickness", "オーダー板厚"), ("course", "設計_設備コース"),
)
NUMBER_FIELDS = frozenset({"thickness", "width", "length", "order_thickness"})

# 土台の値。**どの特殊モードにも当たらない値**にする(1219×2438 は梱包保護材の「上蓋」に当たって上下共用になる)
_BASE = {"spec": "1P0001", "customer": "テスト商事", "ex": "", "material": "A5052", "temper": "H32",
         "yoto": "K100", "thickness": 3.0, "width": 1000.0, "length": 2000.0, "order_thickness": 3.0,
         "course": "HOT PSW KEN"}


@dataclass(frozen=True)
class Preset:
    key: str
    label: str
    expect: str           # 期待する帯(`presenters.selection.BANNER_*`。空 = モードなし)
    note: str
    values: dict = field(default_factory=dict)


# 帯の種類 → 画面の言葉
EXPECT_LABEL = {"": "モードなし", "1p0113": "1P0113 裸梱包", "protec": "プロテック", "1p1185": "1P1185 パレット限定",
                "ex": "EX", "shared": "上下共用", "shared_ex": "上下共用(EX)"}

PRESETS: tuple[Preset, ...] = (
    Preset("normal", "普通(比べる基準)", "", "どの特殊モードにも入らない", {}),
    Preset("bare", "1P0113 裸梱包(包装仕様NO)", "1p0113", "受注の包装仕様NOが 1P0113",
           {"spec": "1P0113", "width": 1000.0, "length": 1800.0}),
    Preset("protec_1216", "プロテック 1P1216", "protec", "プロテック条件(包装仕様NOだけ)",
           {"spec": "1P1216", "customer": "ｺｰﾐ金属"}),
    Preset("protec_1125_in", "プロテック 1P1125(ｵｰﾀﾞｰ厚 10 = 範囲内)", "protec", "プロテック条件 ｵｰﾀﾞｰ厚 3〜15",
           {"spec": "1P1125", "thickness": 10.0, "order_thickness": 10.0}),
    Preset("protec_1125_out", "1P1125(ｵｰﾀﾞｰ厚 35 = 範囲外)", "", "プロテック条件の厚の範囲外なので入らない",
           {"spec": "1P1125", "thickness": 35.0, "order_thickness": 35.0}),
    Preset("limit_1185", "1P1185 パレット限定", "1p1185", "パレット限定条件(ﾅﾒｶﾜｱﾙﾐ・製造 1242〜1249)",
           {"spec": "1P1185", "customer": "ﾅﾒｶﾜｱﾙﾐ", "thickness": 40.0, "order_thickness": 40.0,
            "width": 1247.0, "length": 1247.0}),
    Preset("ex", "EX(輸出)", "ex", "受注の EX_輸出区分 が入っている", {"ex": "EX"}),
    Preset("shared", "上下共用(板厚 1mm 以下)", "shared", "梱包保護材の「上蓋」の行(板厚1mm以下 など)",
           {"thickness": 0.8, "order_thickness": 0.8, "width": 1250.0, "length": 2500.0}),
    Preset("outsource_52s", "外注条件 52S裸 → 1P0113", "1p0113", "外注条件「外注梱包_52S裸」(H197・厚100以上・GFS)",
           {"spec": "", "material": "F52S", "temper": "R", "yoto": "H197", "thickness": 100.0,
            "order_thickness": 100.0, "width": 1544.0, "length": 1544.0, "course": "HOT PSW GFS KEN"}),
    Preset("outsource_75s", "外注条件 75S系 → 1P0122(モードなし)", "", "外注条件「外注梱包_75S系」。1P0122 はパレットで組む",
           {"spec": "1P0001", "material": "A7075S", "temper": "T6511", "yoto": "K434", "thickness": 6.75,
            "order_thickness": 6.75, "course": "HOT PSW GFS KEN"}),
)
BY_KEY = {p.key: p for p in PRESETS}


class TestLotError(Exception):
    """作れない・見つからない(画面に出す文)。"""


def is_test_lot(lot_no: Any) -> bool:
    """テストロットか(倉庫送信などを断るため)。"""
    return bool(_LOT_RE.match(str(lot_no or "").strip().upper()))


def ensure_table(conn: sqlite3.Connection) -> None:
    conn.execute(f'CREATE TABLE IF NOT EXISTS "{TABLE}" (ロット番号 TEXT PRIMARY KEY, 名前 TEXT NOT NULL DEFAULT \'\','
                 " 期待 TEXT NOT NULL DEFAULT '', 設定 TEXT NOT NULL DEFAULT '{}', 作成日時 TEXT NOT NULL DEFAULT '')")


def values_of(preset_key: str, overrides: dict | None = None) -> dict:
    """プリセットの値に、画面で打った値を重ねる(数の欄は数に直す。読めなければ断る)。"""
    preset = BY_KEY.get(preset_key)
    if preset is None:
        raise TestLotError("知らない種類です。")
    values = {**_BASE, **preset.values}
    for key, label in FIELDS:
        if overrides is None or key not in overrides:
            continue
        raw = str(overrides[key] if overrides[key] is not None else "").strip()
        if key in NUMBER_FIELDS:
            try:
                values[key] = float(raw) if raw else 0.0
            except ValueError:
                raise TestLotError(f"{label} は数で入れてください({raw})。") from None
        else:
            values[key] = raw
    return values


def _next_no(conn: sqlite3.Connection) -> str:
    used = {r[0] for r in conn.execute(f'SELECT ロット番号 FROM "{TABLE}"')}
    for n in range(1, 10000):
        no = f"{PREFIX}{n:04d}"
        if no not in used:
            return no
    raise TestLotError("テストロットの番号が尽きました。")


def _is_box(course: str) -> bool:
    from .lot_service import BOX_COURSES
    return any(c in course for c in BOX_COURSES)


def _write(conn: sqlite3.Connection, lot_no: str, v: dict) -> None:
    """手元の仕掛ロット・仕掛引当・仕掛受注へ入れる(前の行は消してから)。"""
    order_no = f"{lot_no}-受注"
    _erase(conn, lot_no)
    box = _is_box(v["course"])
    conn.execute(
        "INSERT INTO 仕掛ロット (ロット番号, 用途コード, 用途名, 製造材質, 製造調質, 製造板厚, 製造板幅, 製造板丈,"
        " オーダー板厚, オーダー板幅, オーダー板丈, 設計_設備コース, 実績_設備コース,"
        " BOX最終実績_設備名, BOX最終実績_板厚, BOX最終実績_板幅, BOX最終実績_板丈, BOX最終実績_枚本数,"
        " 品質グレード_表面処理, 検査番号)"
        " VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        (lot_no, v["yoto"], "テスト", v["material"], v["temper"], v["thickness"], v["width"], v["length"],
         v["order_thickness"], v["width"], v["length"], v["course"], v["course"],
         "BOX" if box else "", v["thickness"] if box else 0, v["width"] if box else 0,
         v["length"] if box else 0, 10 if box else 0, "S", "TEST0000"))
    conn.execute("INSERT INTO 仕掛引当 (ロット番号, 受注番号, 引当数量, 引当調整NO, 引当番号) VALUES (?,?,?,?,?)",
                 (lot_no, order_no, 10, "", f"9{lot_no[-4:]}000"))
    conn.execute(
        "INSERT INTO 仕掛受注 (受注番号, 納入先名称, 包装仕様NO, 取引先名称, 送り先名称, 納送用コメント, 工場用コメント,"
        " VC_表, VC_裏, EX_輸出区分, 材質_比重, 梱包単位_重量, 梱包単位_枚数) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        (order_no, "テスト納入先", v["spec"], v["customer"], "テスト送り先", "テストロット", "テストロット",
         "", "", v["ex"], 2.7, 500.0, 20.0))


def _erase(conn: sqlite3.Connection, lot_no: str) -> None:
    conn.execute("DELETE FROM 仕掛ロット WHERE ロット番号 = ?", (lot_no,))
    conn.execute("DELETE FROM 仕掛引当 WHERE ロット番号 = ?", (lot_no,))
    conn.execute("DELETE FROM 仕掛受注 WHERE 受注番号 = ?", (f"{lot_no}-受注",))


def create(conn: sqlite3.Connection, preset_key: str, overrides: dict | None = None) -> dict:
    """テストロットを1件作る。作ったものを返す。"""
    ensure_table(conn)
    values = values_of(preset_key, overrides)
    if conn.execute(f'SELECT COUNT(*) FROM "{TABLE}"').fetchone()[0] >= MAX_LOTS:
        raise TestLotError(f"テストロットは {MAX_LOTS} 件までです。使い終わったものを消してください。")
    lot_no = _next_no(conn)
    preset = BY_KEY[preset_key]
    with conn:
        conn.execute(f'INSERT INTO "{TABLE}" (ロット番号, 名前, 期待, 設定, 作成日時) VALUES (?,?,?,?,?)',
                     (lot_no, preset.label, preset.expect, json.dumps(values, ensure_ascii=False),
                      datetime.now().isoformat(timespec="seconds")))
        _write(conn, lot_no, values)
    log.info("テストロットを作りました: %s(%s)%s", lot_no, preset.label, values)
    return _row(conn, lot_no)


def _row(conn: sqlite3.Connection, lot_no: str) -> dict:
    r = conn.execute(f'SELECT ロット番号, 名前, 期待, 設定, 作成日時 FROM "{TABLE}" WHERE ロット番号 = ?',
                     (lot_no,)).fetchone()
    if r is None:
        raise TestLotError(f"テストロット {lot_no} はありません。")
    return {"lot_no": r[0], "name": r[1], "expect": r[2], "expect_label": EXPECT_LABEL.get(r[2], r[2]),
            "values": json.loads(r[3] or "{}"), "created": r[4]}


def list_lots(conn: sqlite3.Connection) -> list[dict]:
    ensure_table(conn)
    return [_row(conn, r[0]) for r in conn.execute(f'SELECT ロット番号 FROM "{TABLE}" ORDER BY ロット番号')]


def delete(conn: sqlite3.Connection, lot_no: str) -> None:
    """1件消す(手元の仕掛の行ごと)。"""
    ensure_table(conn)
    lot_no = str(lot_no or "").strip().upper()
    if not is_test_lot(lot_no):
        raise TestLotError("テストロット(TST から始まる番号)だけ消せます。")
    with conn:
        conn.execute(f'DELETE FROM "{TABLE}" WHERE ロット番号 = ?', (lot_no,))
        _erase(conn, lot_no)
    log.info("テストロットを消しました: %s", lot_no)


def reapply(conn: sqlite3.Connection) -> int:
    """覚えているテストロットを手元の仕掛の表へ入れ直す(仕掛台帳の取り込みのあと)。入れた件数。"""
    try:
        ensure_table(conn)
        rows = conn.execute(f'SELECT ロット番号, 設定 FROM "{TABLE}"').fetchall()
        with conn:
            for lot_no, raw in rows:
                _write(conn, lot_no, {**_BASE, **json.loads(raw or "{}")})
    except (sqlite3.Error, ValueError) as exc:
        log.warning("テストロットを入れ直せませんでした: %s", exc)
        return 0
    if rows:
        log.info("テストロットを %s件 入れ直しました", len(rows))
    return len(rows)


REFUSE_WHY = ("テストロット({lot})は確かめ用なので、{what}はできません"
              "(本物の発注・依頼・実績に混ざらないように)。")
