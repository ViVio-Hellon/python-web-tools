"""マスタ管理の決まりごと ── どの表を、誰が、どこで直せるか

**直せる表だけを直す。** 何を直せるか(`MANAGED`)、直せない表はなぜか
(`VIEW_ONLY_WHY`)、誰が直せるか(`can_edit`)、その表はどのファイルに
あるか(`source_for`)を、ここ1か所で決める。

**書き先は取り込み元だけ。** 手元のDBは総入れ替えで取り込まれるので、
手元を直しても次の取り込みで消える。書いたあとにその表だけ取り込み
直す(`_follow`)ところまでが1つの操作。
"""
from __future__ import annotations

import sqlite3
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterable, Optional

# **他の段は名前ではなくモジュールで呼ぶ。** 差し替え(試験の stub)の
# 当て先が持ち主の1か所で済む(`data_sync` を分けたときの教訓)
from . import config, data_sync, db, import_specs, source_db
from .logging_utils import get_logger

log = get_logger("master_admin.common")

# 一度に出す行数。**全部は出さない。**
# 注文管理は数千行あり、全部描いても読めないし、共有から引くだけで待つ。
# 出さなかった分は必ず数で言う(`Page.note`)── 黙って切ると
# 「これで全部だ」と読めてしまう
ROW_LIMIT = 200

# 空欄なら今の日時を入れる列。手で打たせる意味が無く、打ち間違いだけが増える
STAMP_COLUMNS = ("更新日時", "登録日時")


# 行を指す隠しの列名。取り込み元の `rowid` をこの名前で持ち回る。
# **業務の列と衝突しない名前**にする(全角を混ぜてあるのはそのため)
ROW_KEY = "__行"


# ==================================================================
# どの表を扱うか
# ==================================================================
@dataclass(frozen=True)
class Managed:
    """直せる表1つ。"""

    table: str
    label: str
    mark: str
    note: str
    # 一覧で別の枠にまとめる名前(空 = まとめない)。現場の声:「パレット選定にかかわるマスタは別枠に」(VER4.9.4)
    group: str = ""


# パレット選定にかかわる条件の表(プロテック条件・パレット限定条件・外注条件・外注条件明細)の枠
GROUP_PALLET_RULES = "パレット選定にかかわる条件"


# **直せるのは資材課が持っている表だけ。**
# 並びは触る頻度の順(ヒックの法則)。パレットとボードが大半を占める
MANAGED: tuple[Managed, ...] = (
    Managed(config.TBL_PALLET_MASTER, "パレット", "パ",
            "寸法・適合範囲・記号・保管位置・在庫数"),
    Managed(config.TBL_BOARD_MASTER, "ボード", "ボ",
            "ボードの幅丈と種別(ハードボード / IK / プロテック)"),
    Managed(config.TBL_CORNERBOARD_MASTER, "アングル", "ア",
            "アングルの丈"),
    Managed(config.TBL_HOGOZAI, "梱包保護材", "保",
            "板厚・板幅・板丈の範囲と、使う保護材"),
    Managed(config.TBL_MATSUZAI_KAKUZAI, "松板・角材", "松",
            "品名・厚・幅・丈の範囲と発注コード"),
    Managed("アクセス権限", "アクセス権限", "権",
            "誰がどのモードを使えるか"),
    # ---- パレット選定にかかわる条件(別の枠。VER4.9.4) ----
    # 外注条件(`outsource_rules`)。ロットを読んだとき包装仕様NOを決め打つ(1P0122・1P0113 裸梱包など)
    Managed(import_specs.OUTSOURCE_RULE_TABLE, "外注条件", "外",
            "包装仕様NOを決め打つ条件(優先順位の順に見て、最初に当たった行の戻り値にする)",
            GROUP_PALLET_RULES),
    Managed(import_specs.OUTSOURCE_DETAIL_TABLE, "外注条件明細", "明",
            "外注条件の中身。同じ条件番号は「または」、違う条件番号は「かつ」、条件番号が戻ったら別の組",
            GROUP_PALLET_RULES),
    # プロテックモードの発火条件(`protec_rules`)。行を足すと、その包装仕様NO・
    # オーダー寸法でプロテックになる
    Managed(import_specs.PROTEC_RULE_TABLE, "プロテック条件", "プ",
            "プロテックにする包装仕様NOと、ｵｰﾀﾞｰ厚・幅・丈の範囲(空なら見ない)", GROUP_PALLET_RULES),
    # 1P1185モード(パレットを決め打つ)の発火条件と、決め打つパレット(`pallet_limit_rules`)
    Managed(import_specs.PALLET_LIMIT_TABLE, "パレット限定条件(1P1185モード)", "限",
            "パレットを決め打つ包装仕様NO・取引先・製造板幅/丈の範囲と、決め打つ業界・パレット幅/丈",
            GROUP_PALLET_RULES),
    # 看板と置き場の対応(`kanban_shelves`。VER4.8.68)。在庫考慮で、看板が出ている置き場を外す
    Managed(import_specs.KANBAN_SHELF_TABLE, "看板置き場", "看",
            "どの看板がどの置き場の看板か(看板_L1 → lblItem1,lblItem2…)。在庫考慮で使う"),
    # パレット適合閾値(タイトパレット選定基準表)。以前はプログラムに
    # 直接書かれていた数値で、基準が変わっても現場では直せなかった。
    # 触る頻度は低いので末尾に置く
    Managed("PalletDakeThreshold", "パレット閾値(丈)", "丈",
            "丈の帯ごとの、載せられる製品丈の範囲"),
    Managed("PalletHabaThreshold", "パレット閾値(幅)", "幅",
            "幅の帯ごとの、載せられる製品幅の範囲"),
    Managed("PalletAshiThreshold", "パレット閾値(脚数)", "脚",
            "丈の帯ごとの脚の本数"),
    Managed("PalletKetaThreshold", "パレット閾値(桁数)", "桁",
            "幅の帯ごとの桁(松板)の本数"),
    Managed("PalletSymbolMaster", "パレット記号", "記",
            "記号(C1/P1…)ごとの固定適合と桁数・脚数"),
    Managed("PalletIndustryMaster", "パレット業界", "業",
            "業界(1×2/4×8…)ごとの固定適合"),
    Managed("PalletComboMaster", "パレット業界×記号", "組",
            "業界と記号の組合せごとの固定適合(記号・業界より優先)"),
)
BY_TABLE: dict[str, Managed] = {m.table: m for m in MANAGED}

# 直せない表と、その理由。**出さないのではなく、理由を出す。**
# 「なぜこの表だけ直せないのか」が分からないと、画面が壊れて見える
VIEW_ONLY_WHY: dict[str, str] = {
    config.TBL_PALLET_PATTERN:
        "実績から貯まる表です。資材選択で「この配置を覚える」を押すと増えます。",
    config.TBL_WAREHOUSE_ORDER:
        "このツールが書き戻す表です。発注の取り消しは倉庫連携の画面から行います。",
    config.TBL_STOCK_HISTORY:
        "このツールが書き戻す表です。受け払いは簡易在庫の画面から行います。",
    config.TBL_STOCK_RESERVE:
        "このツールが書き戻す表です。在庫の引き当ては倉庫連携、持ち出しは簡易在庫の払い出しで行います。",
    "Form状態管理": "上流の設備が書く表です。",
}
DEFAULT_VIEW_ONLY = "このツールが直す表ではありません。中身の確認だけできます。"


# 「表を持ってくる」(`table_bring`)で足した表の記録。**梱包資材マスタの中に
# 置く** ── どの端末のマスタ管理からも「足した表」として直せるようにするため
# (端末ごとの設定に置くと、足した端末でしか直せない)
BROUGHT_REGISTRY = "ツールで足した表"


def brought_tables(path: Optional[Path]) -> frozenset[str]:
    """「表を持ってくる」で足した表。マスタ管理で直せる。"""
    if path is None:
        return frozenset()
    try:
        rows = source_db.read_query(
            path, f"SELECT 表 FROM {source_db.quote_identifier(BROUGHT_REGISTRY)}")
    except source_db.SourceError:
        return frozenset()                      # まだ1つも足していない
    return frozenset(str(r["表"]) for r in rows if r.get("表"))


# マスタ管理の「列を足す」で足した列の記録。これも**梱包資材マスタの中に置く**
# ── どの端末からでも、足した列を直せる列として出すため。
#   資材課の表(PalletMaster など)は、直せる列が取り込みの列(`import_specs`)に
#   決まっている。足した列はそこに無いので、この記録を見て直せる列に加える
#   「表を持ってくる」で Access の最新にするとき、Access に無いこの列を
#   「消えた列」と見て表を作り直さない(列を残す。値は空になるので先に言う)
ADDED_REGISTRY = "ツールで足した列"

# 記録の表。**マスタ管理の一覧にも、持ってくる表にも出さない**
REGISTRIES = (BROUGHT_REGISTRY, ADDED_REGISTRY)


def added_columns(path: Optional[Path], table: str, *, strict: bool = False) -> dict[str, str]:
    """「列を足す」で足した列 {列名: 型("int"/"real"/"text")}。足した順。

    記録の表が**無い**ときは空(まだ1つも足していない)。**読めない**とき、`strict` なら
    `SourceError`(表の作り直しなど、足した列を消すかどうかを決める呼び手。VER4.8.122。前は読めない
    ときも空にしていたので、足した列を「消えた列」と見て、作り直しで列ごと消していた)。
    """
    if path is None or not table:
        return {}
    try:
        rows = source_db.read_query(
            path, f"SELECT 列, 型 FROM {source_db.quote_identifier(ADDED_REGISTRY)}"
                  " WHERE 表 = ? ORDER BY rowid", [table])
    except source_db.SourceError as exc:
        if strict and not source_db.is_missing_error(str(exc)):
            raise
        return {}                               # まだ1つも足していない(画面に出すだけなら読めないときも)
    return {str(r["列"]): str(r.get("型") or "text") for r in rows if r.get("列")}


# ==================================================================
# パレット適合設定で直す表・列(VER4.8.116)
# ==================================================================
# 現場の声:「極力この機能に関してはマスタをダイレクトに操作させないつくりにしてください。
# 影響範囲が大きいです」。適合範囲を決める表とパレットの寸法は、マスタ管理では見るだけにして、
# パレット適合設定(`fit_setting`。直す表と行を自動で決め、変わるパレットを見せてから書く)へ案内する。
#
# **代わりの無いものは今までどおり直せる**(業務の機能を減らさない): 脚数・桁数の帯、記号ごとの
# 桁数・脚数、パレットごとの桁数・脚数、新しいパレットの行を足す(寸法を入れて足す)、行を消す。
FIT_PAGE = "パレット適合設定"
FIT_PAGE_WHY = ("適合範囲とパレットのサイズは「パレット適合設定」で直します(直す表と行を自動で決め、"
                "変わるパレットを全部見せてから反映します。記録から元に戻せます)。"
                "マスタ管理の「パレット適合設定を開く」から開けます。")
# 表ごと見るだけ(行を足す・直す・消すをしない)
FIT_LOCKED_TABLES: frozenset[str] = frozenset({
    "PalletDakeThreshold", "PalletHabaThreshold", "PalletIndustryMaster", "PalletComboMaster"})
# 行は足せない・消せない。直せるのはここに挙げた列だけ
FIT_ONLY_COLUMNS: dict[str, frozenset[str]] = {
    "PalletSymbolMaster": frozenset({"桁数", "脚数", "備考", "更新日時"}),
}
FIT_ONLY_WHY = {
    "PalletSymbolMaster": ("記号ごとの適合範囲・記号を足すのは「パレット適合設定」で直します。"
                           "ここで直せるのは桁数・脚数・備考だけです(行は足せません・消せません)。"),
}
# 書き換えるときは触らせない列(新しい行を足すときは入れてよい)
FIT_LOCKED_ON_EDIT: dict[str, frozenset[str]] = {
    config.TBL_PALLET_MASTER: frozenset({"幅", "丈"}),
}
# いつも触らせない列(各端末が閾値から計算し直して上書きする。直しても次で消える)
FIT_COMPUTED: dict[str, frozenset[str]] = {
    config.TBL_PALLET_MASTER: frozenset({"巾適合min", "巾適合max", "丈適合min", "丈適合max"}),
}
FIT_COLUMN_NOTE = "パレット適合設定で直します"
FIT_COMPUTED_NOTE = "各端末が閾値から計算する値です(パレット適合設定で直します)"


def fit_locked(table: str) -> bool:
    """表ごと見るだけの表か(パレット適合設定で直す)。"""
    return table in FIT_LOCKED_TABLES


def fit_rows_locked(table: str) -> bool:
    """行を足す・消すをさせない表か。"""
    return table in FIT_LOCKED_TABLES or table in FIT_ONLY_COLUMNS


def fit_table_why(table: str) -> str:
    if table in FIT_LOCKED_TABLES:
        return FIT_PAGE_WHY
    return FIT_ONLY_WHY.get(table, "")


def column_locked(table: str, name: str, *, adding: bool) -> bool:
    """その列をマスタ管理で触らせないか。`adding` は新しい行を足すとき。"""
    if name in FIT_COMPUTED.get(table, frozenset()):
        return True
    only = FIT_ONLY_COLUMNS.get(table)
    if only is not None:
        return name not in only
    return not adding and name in FIT_LOCKED_ON_EDIT.get(table, frozenset())


def view_only_why(table: str) -> str:
    """その表を直せない理由。直せる表なら空。"""
    if table in FIT_LOCKED_TABLES:
        return FIT_PAGE_WHY
    if table in BY_TABLE:
        return ""
    if table in brought_tables(data_sync.find_material_db()):
        return ""
    return VIEW_ONLY_WHY.get(table, DEFAULT_VIEW_ONLY)

# ==================================================================
# 直せるかどうか
# ==================================================================
# 断りの種類。**文言から推し量らない**(設計.md §1)
REFUSE_NOT_ALLOWED = "not_allowed"      # 権限が無い
REFUSE_NOT_EDITABLE = "not_editable"    # この表は直す表ではない
REFUSE_BAD_VALUE = "bad_value"          # 入れた値の形が違う
REFUSE_NO_SOURCE = "no_source"          # 取り込み元に届かない
REFUSE_NO_ROW = "no_row"                # その行がもう無い
REFUSE_WRITE_FAILED = "write_failed"    # 書けなかった
REFUSE_NOT_CREATABLE = "not_creatable"  # この表は作る表ではない
REFUSE_ALREADY = "already"              # もうある
REFUSE_NEED_CONFIRM = "need_confirm"    # 押す前に確かめてもらうことがある


# ==================================================================
# どのファイルにある表か
# ==================================================================
def source_for(table: str) -> Optional[Path]:
    """その表がどのファイルにあるか。**表ごとに置き場所が違う。**

    以前は全部が梱包資材マスタ1つにあった。いまは移植元(VBA)と同じ形で
    別ファイルに分かれているものがある ── 現場の写しがその形で配られて
    いて、梱包資材マスタの中には無いため(現場の指摘:「取り込み元に
    パレット閾値の条件がないのでテーブルを読み込めていない」)。

        パレット適合閾値の7表 … PalletThresholdMaster.sqlite3
        それ以外              … 梱包資材マスタ.sqlite3

    **判断はここ1つ。** 画面も保存も取り込み直しも同じ答えを使う。
    分かれていると、読めた表に書けない(あるいはその逆)が起きる。
    """
    if table in import_specs.THRESHOLD_TABLES:
        return data_sync.find_threshold_db()
    return data_sync.find_material_db()


def source_label(table: str) -> str:
    """その表の取り込み元の呼び名。見つからないときの案内に使う。"""
    if table in import_specs.THRESHOLD_TABLES:
        return f"パレット閾値マスタ({config.THRESHOLD_DB_NAME})"
    return f"梱包資材マスタ({config.MATERIAL_DB_NAME})"


def source_dir(table: str) -> Path:
    if table in import_specs.THRESHOLD_TABLES:
        return config.threshold_db_dir()
    return config.master_db_dir()


# ==================================================================
# 取り込み元に作ってよい表
# ==================================================================
# **このツールが後から足した表だけ**を作る。
#
# 判断の出どころは `import_specs.OPTIONAL_TABLES` ── 「取り込み元に
# 無くても失敗にしない表」は、上流(資材課)が持っていない表、つまり
# このツールが持ち込んだ表だからです。同じ事実を2か所に持たないので、
# ここで別の一覧は作りません。
#
# 逆に PalletMaster のような上流の表は作りません。無いのは資材課側の
# 事情(ファイルが違う・移された)で、空の表を作ってしまうと**その事情が
# 「0件」という形に化けて**、原因を探せなくなります。
def creatable_tables() -> frozenset[str]:
    return frozenset(t for t in import_specs.OPTIONAL_TABLES if t in BY_TABLE)

def can_edit(conn: Optional[sqlite3.Connection], table: str = "") -> tuple[bool, str]:
    """この端末はマスタを直せるか。**直せないなら理由も返す。**

    権限で見る。いま開いているモードでは見ない ── 資材課の人が現場の
    画面を見ているあいだだけ直せなくなるのは、権限の分け方として
    説明が付かない。

    【mode:material だけでは、どの表も書けない】
    以前は mode:material を持つ端末なら無条件にどの表でも書けたが、
    「mode:material を付与してるからってどのマスタもいじれたら困る」
    という現場の判断で、**管理者パスワードを必ずもう一手間はさむ**
    ことにした。資材モードは「マスタを見に来てよい・触ってよい担当か」
    を分け、パスワードは「いま本当に書くつもりか」を確かめる ──
    役割が違う2つの関門を両方通す。
    パスワードの確認は設定画面「パスワード」タブの管理者認証
    (`selection_session`)をそのまま使う ── アプリの起動プロセスに
    1つなので、別の認証をもう1つ持たない。

    【アクセス権限マスタだけは、資材モードが無くても開く】
    書き間違えて全員から mode:material を消してしまうと、直せる人が
    どこにもいなくなる(現場の指摘: 「アクセス権の書き換えミスっちゃうと
    二度と書きかえれなくなっちゃう」)。この表(`access_control.TABLE`)
    だけは資材モードを問わず、パスワードだけで開く復旧経路にしてある。
    """
    from . import access_control, modes, selection_session

    if conn is None:
        return False, "手元のデータベースを開けませんでした。"
    grant = access_control.resolve(conn)
    authenticated = selection_session.get_session(conn).admin
    if not grant.has_master:
        # まだ誰も登録されていない。資材モードを問うと、資材モードに入るための
        # 最初の1行をどこからも入れられなくなるので、**パスワードだけ**を問う。
        #
        # 以前はここで無条件に通していた。現場の梱包資材マスタには
        # アクセス権限の表がまだ無いので、**どの端末からでもパスワード無しで
        # 全部のマスタを書き換えられた**(通しの試験で「未認証」のまま
        # BoardMaster の追加・編集・削除ができた)
        if authenticated:
            return True, ""
        return False, (
            "マスタを直すには管理者パスワードが要ります。"
            "設定画面の「マスタ編集の認証」でパスワードを入れてください"
            f"({access_control.TABLE} に本ツールの権限の行がまだ無いので、"
            "資材モードは問いません)。")

    if table == access_control.TABLE:
        # 資材モードを問わない復旧経路。パスワードだけが関門
        if authenticated:
            return True, ""
        return False, (
            f"{access_control.TABLE} は書き間違えると誰も直せなくなるおそれが"
            "あるので、管理者パスワードを入れないと直せません"
            "(モードは問いません)。"
            "設定画面の「パスワード」タブ「マスタ編集の認証」でパスワードを入れてから、"
            "もう一度この面を開いてください。")

    if not grant.allows_mode(modes.MATERIAL):
        return False, (
            f"マスタを直せるのは{modes.label(modes.MATERIAL)}モードを持つ端末だけです。"
            f"{access_control.TABLE} に {grant.identity.label()} と "
            f"{access_control.mode_permission(modes.MATERIAL)} の行を足してください。"
            "(いまの権限は「いまの状態」の面で確かめられます)")
    if not authenticated:
        return False, (
            f"{modes.label(modes.MATERIAL)}モードに加えて、管理者パスワードを"
            "入れないと直せません。"
            "設定画面の「パスワード」タブ「マスタ編集の認証」でパスワードを入れてから、"
            "もう一度この面を開いてください。")
    return True, ""

@dataclass
class Result:
    ok: bool = True
    message: str = ""
    reason: str = ""

def _write_failed(table: str, exc: Exception) -> Result:
    log.warning("%s へ書けませんでした: %s", table, exc)
    return Result(False, f"取り込み元へ書けませんでした: {exc}", REFUSE_WRITE_FAILED)


# ------------------------------------------------------------------
# 外枠(Rust)に頼む(docs/Rust移行台帳.md の業1)。共有のマスタを見る・書くのは外枠、
# 直せるか・置き場所・書いたあとの取り込み直し(`_follow`)はこちら
# ------------------------------------------------------------------
def _asking() -> bool:
    from . import shell_events
    return shell_events.asking("業1")


def _ask_write(what: str, conn: sqlite3.Connection, table: str, path: Optional[Path],
               **fields: Any) -> Result:
    from . import access_control, app_config, db, import_diag, selection_session, shell_events
    allowed, why = can_edit(conn, table)
    places: dict[str, Any] = {"refused": None if allowed else why}
    found = None
    if allowed:
        found = path or source_for(table)
        material = found if path is None and table not in import_specs.THRESHOLD_TABLES else data_sync.find_material_db()
        places |= {"path": str(found or ""), "material": str(material or ""), "label": source_label(table),
                   "dir": str(source_dir(table)), "admin": selection_session.get_session(conn).admin,
                   "pc": access_control.current_identity().pc_name, "backup": str(app_config.local_dir("backup")),
                   "diag": str(import_diag.path_for()), "now": db.now_db_string()}
    try:
        got = shell_events.ask(what, conn=conn, table=table, **places, **fields)
    except shell_events.ShellGone as exc:
        # 書けたのか分からない。行は「画面が見ていたとおり」のときだけ書くので、出し直してから押し直せば2度は書かない
        log.error("マスタ管理: %s の答えがありません: %s", what, exc)
        return Result(False, f"答えが返りませんでした({exc})。一覧を出し直して、直っているか確かめてください。",
                      REFUSE_WRITE_FAILED)
    if got["ok"] and what != "master_drop":          # 消した表は手元に取り込んでいない
        return Result(True, got["message"] + _follow(conn, found, table))
    return Result(got["ok"], got["message"], got["reason"])


def _label(table: str) -> str:
    return table

def _follow(conn: sqlite3.Connection, path: Path, table: str) -> str:
    """書いた表だけを取り込み直して、手元を追いつかせる。

    ここを飛ばすと、取り込み元は直っているのに画面の動きは変わらない
    ── **直したのに効かない**が一番たちが悪い。
    """
    if table not in import_specs.IMPORT_SPECS:
        # 持ってきた表など、このツールが手元へ取り込まない表。取り込み元に
        # 書けたらそれで終わり(手元に写しは無い)
        return "。"
    try:
        result = data_sync.import_tables(
            conn, path, {table: import_specs.IMPORT_SPECS[table]},
            required=import_specs.REQUIRED_KEY_COLUMNS,
            blank_is_missing=import_specs.BLANK_IS_MISSING,
            optional=import_specs.OPTIONAL_TABLES,
            fallbacks=import_specs.NULL_FALLBACKS)
    except sqlite3.Error as exc:                 # pragma: no cover - 上流で拾う
        log.warning("%s を取り込み直せません: %s", table, exc)
        return "。ただし手元に取り込めなかったので「まとめて取り込み」を押してください"

    # **入ったかどうかは `imported` で見る。** `errors` には「入ったが
    # 言っておくべきこと」(元に無い列があった等)も混ざるので、これを
    # 失敗として読むと、直せているのに「失敗しました」と出る
    if table not in result.imported:
        return "。ただし手元に取り込めませんでした: " + " / ".join(result.errors)

    notes = [f"手元も{result.imported[table]}件に更新しました"]
    # 開いている画面へ「マスタが変わった」を知らせる(倉庫送信・作業長などを描き直す。VER4.8.94)
    from . import master_state
    master_state.changed()
    if table in import_specs.THRESHOLD_TABLES:
        # **閾値を直しただけでは、パレットの適合範囲は変わりません。**
        # 適合範囲はマスタの列に書いてあり、閾値から計算し直して初めて
        # 入ります。ここを飛ばすと「基準表は直したのに、選定の結果が
        # 変わらない」になる(PalletMaster を直したときと同じ理由)
        from . import pallet_service
        summary = pallet_service.recompute_fit_ranges(conn)
        notes.append("適合範囲も計算し直しました" if summary.ok
                     else f"ただし適合範囲の再計算に失敗しました({summary.error})")
    if table == config.TBL_PALLET_MASTER:
        # 寸法を直したら適合範囲も変わる。取り込みと同じ後始末をする
        # (`data_sync.import_master` と同じ理由)
        from . import pallet_service
        summary = pallet_service.recompute_fit_ranges(conn)
        notes.append("適合範囲も計算し直しました" if summary.ok
                     else f"ただし適合範囲の再計算に失敗しました({summary.error})")
    if table == import_specs.PROTEC_RULE_TABLE:
        # 開いているロットも判定し直す(VER4.8.98。`SelectionSession._follow_protec_master`)
        notes.append("この端末では開いているロットにもすぐ効きます(判定が変わったら選んだボードを外します)。"
                     "ほかの端末は、次の取り込みのあとから効きます")
    if table == config.TBL_HOGOZAI:
        # 開いているロットの使用保護材も引き直す(VER4.8.99。`SelectionSession._follow_hosozai_master`)
        notes.append("この端末では開いているロットにもすぐ効きます(上下共用が変わったら選んだボードを外します)。"
                     "ほかの端末は、次の取り込みのあとから効きます")
    if table == import_specs.PALLET_LIMIT_TABLE:
        # 開いているロットも判定し直す(VER4.8.100。`SelectionSession._follow_limit_master`)
        notes.append("この端末では開いているロットにもすぐ効きます(限定に合わないパレットは外します)。"
                     "ほかの端末は、次の取り込みのあとから効きます")
    if table in (import_specs.OUTSOURCE_RULE_TABLE, import_specs.OUTSOURCE_DETAIL_TABLE):
        # 包装仕様NOの決め打ちはロットを読むときに決まる(VER4.9.4)
        notes.append("次にロットを開いたときから効きます(開いているロットは、ロット検索から開き直してください)。"
                     "ほかの端末は、次の取り込みのあとから効きます")
    if table == import_specs.KANBAN_SHELF_TABLE:
        # 在庫考慮の地図もすぐ作り直す(VER4.8.101。`SelectionSession._follow_stock_master`)
        notes.append("この端末では在庫考慮の地図にもすぐ効きます。"
                     "ほかの端末は、次の取り込みのあとから効きます")
    if table == "アクセス権限":
        # 権限はこの端末ではすぐ効く(VER4.8.108〜。画面は起動時の権限によらず用意し、
        # 開いているモードの権限を外したら使えるモードへ切り替える。`app.follow_grant`)
        notes.append("権限はこの端末ではすぐ効きます(開いているモードの権限を外したら、使えるモードへ切り替えます)。"
                     "ほかの端末は、次の取り込みのあとから効きます")
    if result.errors:
        # 取り込みが言いたいこと。**黙って捨てない**
        notes.append("なお " + " / ".join(result.errors))
    return "。" + "、".join(notes) + "。"
