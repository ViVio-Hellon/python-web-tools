"""配布設定 ── 1台で決めた設定を、配った先の端末でそのまま使う

【なぜ要るのか】
設定(取り込み元の置き場所・図面URL・自動取り込み・管理者パスワード)は
端末ごとの `data\\user_config.json` に入ります。配った先で1台ずつ設定画面を
開いて打ち直すのは手間で、打ち間違えると**別のファイルを読み書きする**
端末ができてしまいます(置き場所は取り込みと書き戻しの相手そのもの)。

【流れ】
    1. 1台で起動して設定し、設定画面の「配布設定」で書き出す
    2. ツールのフォルダの直下に `配布設定\\` ができ、配るものが全部そこに入る
    3. フォルダごと配る(`scripts\\make_dist.bat` を使うと `data\\` などが紛れない)
    4. 配った先は起動したとき `配布設定\\` を見つけて読み込む

【`配布設定\\` の中身】**配布先に関わるものはここだけ**に置きます。

    配布設定\\
      設定.json            置き場所・図面URL・自動取り込み・書き出し先・
                           管理者パスワード(撹拌した値)・拠点(選んだときだけ)
      配置図\\
        floor_plan.json    棚検索の配置図(選んだときだけ)
        pallet_map.json    簡易在庫の保管位置マップ(選んだときだけ)
      はじめに読む.txt     何が入っているか・配った先で何が起きるか

配置図は普通のファイルなので、差し替えたいときは置き換えるだけで済みます。
`data\\` は端末ごとの中身で、ここには混ぜません。出荷時の既定の配置図は
プログラム側(`packaging_tool\\*_default.json`)にあり、配布設定に配置図が
無い端末はそれを使います。

【読み込むときの決まり】**その端末で変えたものは上書きしません。**

    設定     … 無い項目・**空の項目**は埋める。その端末で入れた値はそのまま
    配置図   … その端末で配置を保存していなければ入れる

**新しい配布設定が置かれたら**(前に読んだものと中身が違えば)、
**前の配布設定のまま変えていない項目**は新しい値で入れ替えます。
端末で変えた項目だけはそのまま残します。

(以前は「すでにあるものは読み込まない」だけだったので、2つの穴があった ──
現場の声「配布先で設定しないことがある」:
  ・空の値(空欄のまま保存した置き場所・既定に戻した管理者パスワード)も
    「すでにある」と数え、いつまでも埋めなかった
  ・設定を直して配り直しても、一度読んだ端末は前の値のままだった)

起動のたびに見に行きますが、同じ配布設定は2度は読みません。端末で直した
値が戻されることもありません。狙って揃えたいときは、設定画面の
「配布設定を読み込み直す」(管理者パスワード)で上書きします。

【パスワード】書き出す・消す・読み込み直すには管理者パスワードが要ります。
起動時の読み込みには要りません ── `配布設定\\` を置いたのは、フォルダを
配った管理者本人だからです。
"""
from __future__ import annotations

import hashlib
import json
import os
import platform
import shutil
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Optional

from . import admin_password, config, db, user_settings
from .logging_utils import get_logger

log = get_logger("distribution")

# `配布設定\\` の置き場所(ツールのフォルダの直下)
DIR = Path(os.environ.get("PACKAGING_TOOL_DISTRIBUTION_DIR",
                          str(config.BASE_DIR / "配布設定")))
SETTINGS_NAME = "設定.json"
MAPS_DIRNAME = "配置図"
README_NAME = "はじめに読む.txt"

FORMAT = 1

# この端末が最後に読み込んだとき(設定画面に出すだけ)
KEY_APPLIED = "distribution_applied"

# 入れられるもの: (鍵, 画面の名前, 既定で入れるか)
#
# 鍵は `user_config.json` の鍵そのもの。**拠点だけは既定で外す**(端末ごとに違う)
ITEMS: tuple[tuple[str, str, bool], ...] = (
    (config.KEY_MASTER_DB_DIR, "梱包資材マスタの置き場所", True),
    (config.KEY_LOT_DB_DIR, "仕掛台帳の置き場所", True),
    (config.KEY_LOT_DB_DIR2, "仕掛台帳の2つ目の置き場所", True),
    (config.KEY_LOT_DB2_FILES, "仕掛台帳の2つ目のファイル名(LS4LOT の2つ目の名前も)", True),
    (config.KEY_LS4_DB_DIR, "LS4LOT の置き場所", True),
    (config.KEY_LS4_DB_NAME, "LS4LOT のファイル名", True),
    # 日報データの置き場所(VER4.9.8。予定ロットを日報から作業済みにする)
    (config.KEY_NIPPOU_DB_DIR, "日報データの置き場所", True),
    (config.KEY_KANBAN_DB_DIR, "看板マスタの置き場所", True),
    (config.KEY_THRESHOLD_DB_DIR, "パレット閾値マスタの置き場所", True),
    (config.KEY_SPEC_SHEET_URL, "包装仕様書の図面URL", True),
    (config.KEY_AUTO_IMPORT, "起動時の自動取り込み", True),
    (config.KEY_EXPORT_DIR, "書き出し先", True),
    (config.KEY_ORDER_CSV_DIR, "発注CSVの出力先", True),
    # ログの出力先(VER4.8.124。現場の声:「ログの出力パスも配布設定に入れてほしい」)。読み込んだらその場で
    # 書き先を切り替える(`trace_log.apply_log_dir`)。届かないフォルダなら既定の場所に書き、理由を出す
    (config.KEY_LOG_DIR, "ログの出力先", True),
    (admin_password.KEY, "管理者パスワード", True),
    (user_settings.KEY_POSITION, "拠点(ラインごとに違う)", False),
)
ITEM_KEYS = frozenset(key for key, _, _ in ITEMS)
ITEM_LABELS = {key: label for key, label, _ in ITEMS}

# 配置図: (鍵 = ファイル名の本体, 画面の名前)
MAPS: tuple[tuple[str, str], ...] = (
    ("floor_plan", "棚検索の配置図"),
    ("pallet_map", "簡易在庫の保管位置マップ"),
)
MAP_KEYS = frozenset(key for key, _ in MAPS)
MAP_LABELS = dict(MAPS)

REFUSE_NEED_PASSWORD = "need_password"
REFUSE_BAD_INPUT = "bad_input"
REFUSE_FAILED = "failed"


def settings_path(base: Optional[Path] = None) -> Path:
    return (base or DIR) / SETTINGS_NAME


def map_file(key: str, base: Optional[Path] = None) -> Path:
    return (base or DIR) / MAPS_DIRNAME / f"{key}.json"


def _terminal_map(key: str) -> Path:
    """その端末で保存した配置図(`data\\`)。"""
    from . import floor_plan, pallet_map
    return floor_plan.USER_PATH if key == "floor_plan" else pallet_map.USER_PATH


@dataclass
class Result:
    ok: bool = True
    message: str = ""
    reason: str = ""
    applied: list[str] = field(default_factory=list)
    kept: list[str] = field(default_factory=list)   # すでにあったので読まなかったもの


# ------------------------------------------------------------------
# 読む
# ------------------------------------------------------------------
@dataclass
class Bundle:
    """置いてある `配布設定\\` の中身。"""

    settings: dict[str, Any]
    maps: dict[str, Path]              # 鍵 → 配置図のファイル
    created_at: str = ""
    created_on: str = ""

    def fingerprint(self) -> str:
        """中身の指紋。書き出し直した・手で .json を差し替えた、で変わる。"""
        h = hashlib.sha256(json.dumps(self.settings, sort_keys=True,
                                      ensure_ascii=False).encode("utf-8"))
        for key in sorted(self.maps):
            h.update(key.encode("utf-8"))
            h.update(_file_digest(self.maps[key]).encode("ascii"))
        return h.hexdigest()


def read() -> Optional[Bundle]:
    """置いてある配布設定。無い・読めない・形が違うなら None。

    `設定.json` が無くても、配置図だけ置いてあれば読む(配置図だけ配りたい、
    に応える)。
    """
    if not DIR.is_dir():
        return None
    settings: dict[str, Any] = {}
    meta: dict[str, Any] = {}
    path = settings_path()
    if path.exists():
        try:
            data = json.loads(path.read_text(encoding="utf-8-sig"))
        except (OSError, ValueError) as exc:
            log.warning("配布設定を読めませんでした: %s", exc)
            return None
        if not isinstance(data, dict) or data.get("format") != FORMAT:
            log.warning("配布設定の形が違うため読みません: %s", path)
            return None
        raw = data.get("settings") or {}
        settings = {k: v for k, v in raw.items() if k in ITEM_KEYS}   # 知らない鍵は捨てる
        meta = data
    maps = {key: map_file(key) for key in MAP_KEYS if map_file(key).is_file()}
    if not settings and not maps:
        return None
    return Bundle(settings=settings, maps=maps,
                  created_at=str(meta.get("created_at", "")),
                  created_on=str(meta.get("created_on", "")))


def summary() -> dict[str, Any]:
    """設定画面に出す、配布設定のいま。**パスワードの値は出さない。**"""
    bundle = read()
    applied = user_settings.get(KEY_APPLIED)
    out: dict[str, Any] = {
        "exists": bundle is not None,
        "path": str(DIR),
        "items": [{"key": k, "label": label, "default": default}
                  for k, label, default in ITEMS],
        "maps": [{"key": k, "label": label} for k, label in MAPS],
        "applied_at": applied.get("at", "") if isinstance(applied, dict) else "",
        # 配布設定を読めなかった理由(この端末の設定ファイルを読めない・壊れている。VER4.8.123)
        "problem": _problem,
        "contents": [],
        "created_at": "",
        "created_on": "",
    }
    if bundle is None:
        return out
    contents = [{"label": ITEM_LABELS[key],
                 "value": "(設定済み)" if key == admin_password.KEY else _show(value)}
                for key, value in bundle.settings.items()]
    contents += [{"label": MAP_LABELS[key], "value": f"{MAPS_DIRNAME}\\{path.name}"}
                 for key, path in bundle.maps.items()]
    out.update(contents=contents, created_at=bundle.created_at,
               created_on=bundle.created_on)
    return out


def _show(value: Any) -> str:
    if isinstance(value, bool):
        return "する" if value else "しない"
    if isinstance(value, dict):
        # 仕掛台帳の2つ目のファイル名など。「名前 / 名前」で見せる({…} のままにしない)
        return " / ".join(str(v) for v in value.values()) or "(既定)"
    text = str(value)
    return text if text else "(既定)"


# ------------------------------------------------------------------
# 書き出す(配る側)
# ------------------------------------------------------------------
def export(password: str, items: list[str], maps: list[str]) -> Result:
    """**この端末のいまの設定**を `配布設定\\` に書き出す(前の中身は置き換える)。

    この端末で一度も変えていない項目は入れない ── 配った先も同じ既定で
    動くので要らない(空で上書きしないためにも入れない)。配置図は、この端末で
    保存したものがあればそれを、無ければ**出荷時の既定**を入れる。
    """
    if not admin_password.verify(str(password or "")):
        return Result(False, "配布設定を書き出すには管理者パスワードが要ります。",
                      REFUSE_NEED_PASSWORD)
    unknown = [k for k in list(items) + list(maps)
               if k not in ITEM_KEYS and k not in MAP_KEYS]
    if unknown:
        return Result(False, f"知らない項目です: {', '.join(unknown)}",
                      REFUSE_BAD_INPUT)
    if not items and not maps:
        return Result(False, "入れる項目を1つ以上選んでください。", REFUSE_BAD_INPUT)

    try:
        current = user_settings.load_all_strict()
    except user_settings.SettingsUnreadable as exc:
        # 読めないのに書き出すと「既定のまま」の空の配布設定になる(VER4.8.122)
        return Result(False, f"この端末の設定ファイルを読めないので、書き出しませんでした({exc})。",
                      REFUSE_FAILED)
    settings = {k: current[k] for k in items if k in current}
    defaults = [ITEM_LABELS[k] for k in items if k not in current]
    map_sources = {key: _map_source(key) for key in maps}
    if not settings and not map_sources:
        return Result(False, "書き出せる設定が無いので、フォルダは作っていません("
                      + "・".join(defaults)
                      + " はこの端末で変えていないため既定のままです。配置図を選べば、"
                      "配置図だけでも書き出せます)。", REFUSE_BAD_INPUT)

    # **フォルダの中へ直接書き、ファイルごとに置き換える。**
    # 以前は「別名で作る → 前のフォルダを消す → 名前を付け替える」だったが、
    # Windows では作った直後のフォルダをウイルス対策・検索の索引が掴んでいて
    # 付け替えが失敗することがある。そのときは前のフォルダだけ消えて
    # 新しいものもできない(現場の声:「配布先設定をしたのにフォルダが
    # できていなかった」)。ファイル単位の置き換え(`os.replace`)なら、
    # 失敗しても前のファイルが残る。設定.json は最後に書く ── 配った先は
    # 設定.json を見て読むので、途中で止まっても半端な設定は読まれない
    meta = {"format": FORMAT, "created_at": db.now_db_string(),
            "created_on": platform.node(), "settings": settings}
    try:
        (DIR / MAPS_DIRNAME).mkdir(parents=True, exist_ok=True)
        for key in MAP_KEYS:
            target = map_file(key)
            if key in map_sources:
                _replace_file(target, map_sources[key].read_bytes())
            elif target.exists():
                target.unlink()                 # 今回は配らない配置図
        _replace_file(DIR / README_NAME,
                      _readme(meta, list(map_sources)).encode("utf-8-sig"))
        _replace_file(settings_path(),
                      json.dumps(meta, ensure_ascii=False, indent=2).encode("utf-8"))
    except OSError as exc:
        log.warning("配布設定を書き出せませんでした: %s", exc)
        return Result(False, f"配布設定を書き出せませんでした: {DIR.resolve()} ({exc})。"
                             "フォルダに書く権限があるか、開いているファイルが無いか"
                             "確かめてください。", REFUSE_FAILED)
    # **書けたことを読んで確かめる。** 書いたつもりで無い、を黙って通さない
    written = read()
    if written is None:
        return Result(False, f"配布設定を書いたはずの {DIR.resolve()} から読み直せませんでした。",
                      REFUSE_FAILED)
    # 書き出した端末は、いまの値がそのまま配布設定の値
    _mark_applied(written, settings,
                  {key: _file_digest(path) for key, path in written.maps.items()})

    names = [ITEM_LABELS[k] for k in settings] + [MAP_LABELS[k] for k in map_sources]
    message = (f"配布設定を書き出しました({len(names)}項目): {DIR.resolve()} 。"
               "配るときは scripts\\make_dist.bat で"
               "配布用フォルダを作ってください(このフォルダも入ります)。")
    if defaults:
        message += (" 既定のままなので入れていないもの(配った先も既定で動きます): "
                    + "・".join(defaults) + "。")
    log.info("配布設定を書き出しました: %s", ", ".join(names))
    return Result(True, message, applied=names)


def _replace_file(target: Path, data: bytes, *, tries: int = 5) -> None:
    """`target` を中身ごと置き換える。**Windows で一時的に掴まれていたら待ってやり直す。**

    いったん隣に書いてから `os.replace` で差し替えるので、途中で失敗しても
    前のファイルは壊れない。
    """
    tmp = target.with_name(target.name + ".書き出し中")
    for attempt in range(1, tries + 1):
        try:
            tmp.write_bytes(data)
            os.replace(tmp, target)
            return
        except PermissionError:
            if attempt == tries:
                raise
            time.sleep(0.2 * attempt)
        finally:
            if tmp.exists():
                try:
                    tmp.unlink()
                except OSError:
                    pass


def _map_source(key: str) -> Path:
    """配る配置図の元。この端末で保存したもの、無ければ出荷時の既定。"""
    from . import floor_plan, pallet_map
    own = _terminal_map(key)
    if own.exists():
        return own
    return floor_plan.DEFAULT_PATH if key == "floor_plan" else pallet_map.DEFAULT_PATH


def _readme(meta: dict[str, Any], maps: list[str]) -> str:
    lines = [
        "梱包資材総合ツール 配布設定",
        "",
        f"作成: {meta['created_at']}({meta['created_on']})",
        "",
        "このフォルダに入っているもの",
    ]
    for key, value in meta["settings"].items():
        shown = "(設定済み)" if key == admin_password.KEY else _show(value)
        lines.append(f"  {ITEM_LABELS[key]}: {shown}")
    for key in maps:
        lines.append(f"  {MAP_LABELS[key]}: {MAPS_DIRNAME}\\{key}.json")
    lines += [
        "",
        "配った先で起きること",
        "  起動したときにこのフォルダを読み込みます。",
        "  無い項目・空の項目は埋めます。書き出し直したものなら、前の配布のまま変えていない",
        "  項目も新しい値に入れ替えます。その端末で変えた設定・保存した配置図は上書きしません。",
        "  揃えたいときは、設定画面の「配布設定」→「配布設定を読み込み直す」。",
        "",
        "配置図を差し替えたいとき",
        f"  {MAPS_DIRNAME} の中の .json を置き換えてください(配置編集で「配置を保存」した",
        "  端末の data\\floor_plan.json / pallet_map.json と同じ形です)。",
        "",
    ]
    return "\n".join(lines)


def remove(password: str) -> Result:
    if not admin_password.verify(str(password or "")):
        return Result(False, "配布設定を消すには管理者パスワードが要ります。",
                      REFUSE_NEED_PASSWORD)
    try:
        if DIR.exists():
            shutil.rmtree(DIR)
    except OSError as exc:
        return Result(False, f"消せませんでした: {exc}", REFUSE_FAILED)
    log.info("配布設定を消しました")
    return Result(True, "配布設定を消しました。この端末の設定はそのままです。")


# ------------------------------------------------------------------
# 読み込む(配られた側)
# ------------------------------------------------------------------
def _mark_applied(bundle: Optional["Bundle"] = None, values: Optional[dict] = None,
                  maps: Optional[dict] = None, *, touched: bool = True) -> None:
    """読み込んだ(書き出した)ことを覚える。

    `fingerprint` … どの配布設定を読んだか(中身から作る。手で .json を
                     差し替えても変わる)
    `values`      … そのとき配布設定から入った値(項目ごと)
    `maps`        … そのとき入れた配置図の中身の指紋
    次に**違う**配布設定が来たとき、端末の値がここと同じなら「配布のまま
    変えていない」とみなして入れ替える。
    """
    prev = _applied_record()
    record = {
        "at": db.now_db_string() if touched else prev.get("at", ""),
        "fingerprint": bundle.fingerprint() if bundle is not None else prev.get("fingerprint", ""),
        "values": {**prev.get("values", {}), **(values or {})},
        "maps": {**prev.get("maps", {}), **(maps or {})},
    }
    user_settings.save(KEY_APPLIED, record)


def _applied_record() -> dict[str, Any]:
    raw = user_settings.get(KEY_APPLIED)
    if not isinstance(raw, dict):
        return {}
    return {"at": str(raw.get("at", "")), "fingerprint": str(raw.get("fingerprint", "")),
            "values": dict(raw.get("values") or {}), "maps": dict(raw.get("maps") or {})}


def _blank(value: Any) -> bool:
    """空の値。**入っていないのと同じ**に扱う(空欄のまま保存した置き場所、
    既定に戻した管理者パスワード)。`False` は「しない」という値なので空ではない。"""
    return value is None or (isinstance(value, str) and not value.strip())


def _file_digest(path: Path) -> str:
    try:
        return hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError:
        return ""


REFUSE_UNREADABLE = "settings_unreadable"     # たまたま読めない(あとで読み直す)
REFUSE_BROKEN = "settings_broken"             # 壊れていて読めない

# 配布設定を読めなかった理由(設定画面に出す)。読めたら空に戻す
_problem = ""
# たまたま読めなかったとき、裏で読み直す間隔と回数(VER4.8.123。15秒ごとに10分まで)
RETRY_EVERY_SEC = 15.0
RETRY_TIMES = 40
_retrying = threading.Event()


def problem() -> str:
    """配布設定をいま読めていない理由(読めていれば空)。設定画面に出す。"""
    return _problem


def _apply(bundle: Bundle, *, overwrite: bool) -> Result:
    global _problem
    result = Result()
    # **この端末の設定ファイルを読めないときは、空とみなして配布設定を当てない**(VER4.8.122)。空とみなすと
    # 「この端末に無いもの」が全部になり、この端末で入れた値まで配布の値で上書きする(別ツールで起きた)。
    # 読めない理由で分ける(VER4.8.123): **たまたま読めない**なら読み直してから(`load_all_strict` が
    # 少し待って読み直す。それでもだめなら裏で読み直す。`apply_on_start`)、**壊れている**なら、そう言って読まない
    try:
        current = user_settings.load_all_strict()
    except user_settings.SettingsUnreadable as exc:
        if exc.broken:
            _problem = (f"この端末の設定ファイルが壊れていて読めないので、配布設定は読みませんでした({exc})。"
                        "ファイルを直すか消すと、次の起動で配布設定を読みます。")
            log.warning("%s", _problem, extra={"keep": True, "kind": "設定ファイルが壊れている"})
            return Result(False, _problem, REFUSE_BROKEN)
        _problem = (f"この端末の設定ファイルをいま読めないので、配布設定はあとで読み直します({exc})。")
        log.warning("%s", _problem)
        return Result(False, _problem, REFUSE_UNREADABLE)
    _problem = ""
    record = _applied_record()
    # 前に読んだものと違う配布設定か(初めてなら「前」は無い)
    renewed = bool(record.get("fingerprint")) and record["fingerprint"] != bundle.fingerprint()
    given: dict[str, Any] = {}
    for key, value in bundle.settings.items():
        have = current.get(key)
        if overwrite or key not in current or _blank(have):
            take = True
        elif have == value:
            given[key] = value                          # もう同じ値
            continue
        elif renewed and key in record["values"] and have == record["values"][key]:
            take = True                                 # 前の配布のまま変えていない
        else:
            take = False
        if take and user_settings.save(key, value):
            result.applied.append(ITEM_LABELS[key])
            given[key] = value
        elif not take:
            result.kept.append(ITEM_LABELS[key])        # この端末で入れた値
    from . import map_data
    given_maps: dict[str, str] = {}
    for key, src in bundle.maps.items():
        dest = _terminal_map(key)
        src_digest = _file_digest(src)
        dest_digest = _file_digest(dest) if dest.exists() else ""
        if dest_digest and dest_digest == src_digest:
            given_maps[key] = src_digest                # もう同じ中身
            continue
        if not (overwrite or not dest.exists()
                or (renewed and dest_digest and record["maps"].get(key) == dest_digest)):
            result.kept.append(MAP_LABELS[key])         # この端末で保存した配置
            continue
        try:
            plan = map_data.read_json(src)
        except map_data.MapUnreadable as exc:
            plan = None
            log.warning("配布設定の配置図を読めません: %s", exc)
        if not isinstance(plan, dict):
            log.warning("配布設定の配置図を読めません: %s", src)
            continue
        if map_data.write_json(dest, plan):
            result.applied.append(MAP_LABELS[key])
            given_maps[key] = _file_digest(dest)
    _mark_applied(bundle, given, given_maps, touched=bool(result.applied))
    if ITEM_LABELS[config.KEY_LOG_DIR] in result.applied:
        # ログの出力先を読み込んだ。**次の行から**新しい場所へ書く(前の場所にも移ったことを残す)
        from . import trace_log
        trace_log.apply_log_dir()
    return result


def apply_on_start() -> Result:
    """起動時に呼ぶ。`配布設定\\` があれば、**その端末に無いものだけ**読む。

    この端末の設定ファイルを**たまたま読めない**ときは、裏で読み直して、読めたら配布設定を読む
    (VER4.8.123。読まないままにしない)。**壊れている**ときは読まず、設定画面と記録にそう出す。
    """
    bundle = read()
    if bundle is None:
        return Result(True, "")
    result = _apply(bundle, overwrite=False)
    if result.reason == REFUSE_UNREADABLE:
        _retry_in_background()
    if result.applied:
        log.info("配布設定を読み込みました: %s(すでにあったので読まなかったもの: %s)",
                 ", ".join(result.applied), ", ".join(result.kept) or "なし")
        result.message = "配布設定を読み込みました"
    return result


def _retry_in_background(*, every: float | None = None, times: int | None = None) -> bool:
    """**たまたま読めなかった**ときに、裏で読み直して配布設定を読む。走らせたら True(同時に2本は走らせない)。"""
    if _retrying.is_set():
        return False
    _retrying.set()
    wait = RETRY_EVERY_SEC if every is None else every
    count = RETRY_TIMES if times is None else times

    def runner() -> None:
        try:
            for _ in range(count):
                time.sleep(wait)
                bundle = read()
                if bundle is None:
                    return
                result = _apply(bundle, overwrite=False)
                if result.reason == REFUSE_UNREADABLE:
                    continue
                if result.applied:
                    log.info("配布設定を読み直して読み込みました: %s(すでにあったので読まなかったもの: %s)",
                             ", ".join(result.applied), ", ".join(result.kept) or "なし")
                return
            log.warning("配布設定を読めませんでした(この端末の設定ファイルを%s回読み直しても読めませんでした)。"
                        "次の起動でもう一度読みます", count,
                        extra={"keep": True, "kind": "設定を保存できない"})
        finally:
            _retrying.clear()

    threading.Thread(target=runner, daemon=True, name="distribution-retry").start()
    return True


def reapply(password: str) -> Result:
    """設定画面から。**すでにあるものも上書きして**読み込み直す。"""
    if not admin_password.verify(str(password or "")):
        return Result(False, "配布設定を読み込み直すには管理者パスワードが要ります。",
                      REFUSE_NEED_PASSWORD)
    bundle = read()
    if bundle is None:
        return Result(False, "配布設定が置かれていません。", REFUSE_BAD_INPUT)
    result = _apply(bundle, overwrite=True)
    if result.reason == REFUSE_UNREADABLE:
        return Result(False, "この端末の設定ファイルをいま読めないので、読み込み直していません。"
                             "少し待ってから、もう一度押してください。", REFUSE_UNREADABLE)
    if not result.ok:
        return result
    _reload_map_sessions()
    result.message = f"配布設定を読み込みました({len(result.applied)}項目)"
    return result


def _reload_map_sessions() -> None:
    """配置図を入れ替えたら、開いている図の作業状態を作り直す。"""
    from . import layout_session, pallet_map_session
    layout_session.reset_session()
    pallet_map_session.reset_session()
