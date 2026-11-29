"""資材選択から「出す」もの ── 帳票と倉庫送信

VBA `btnPrint_Click` / `btnCutRequest_Click` /
`build_warehouse_orders` から**判断とデータ組み立てを抜き出した**もの。

【なぜ画面から抜くのか】
どれも「いまの選定内容から1件のデータを組み立てる」処理で、
ウィジェットには一切依存していない。tkinter版は入力欄やツリーの選択から
直接値を読んでいたが、その読み取りは**セッションが持っている値**に
置き換えられる。抜いておけば画面なしで検証できる(Phase 8 で `ui/` を
消したあとも残る)。

【文言はここが持つ】
「先にロット検索でロットを確定してください。」のような断りの文言は
サーバが持つ(設計書 §6.1)。tkinter版の `messagebox` の文言をそのまま
移してあるので、現場が覚えている言葉が変わらない。
"""
from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Optional

from .. import lot_service, printing, reports, work_context
from .. import special_packaging as spk
from ..logging_utils import get_logger

log = get_logger("presenters.outputs")

# 帳票の種類。URL は `app/routes/selection.py` が登録するもの
REPORT_LABEL = "label"
REPORT_CUT = "cut-request"
REPORT_PLAN = "plan"


@dataclass
class Refusal:
    """断り。`reason` は呼び出し側がHTTPステータスを決めるための種別。"""

    message: str
    reason: str


# 断りの種類(`selection_session` と同じ語を使う)
NEEDS_LOT = "needs_lot"
NEEDS_SIZES = "needs_sizes"
NEEDS_BOARDS = "no_candidates"
# 作業長の端末ではない(倉庫送信。VER4.8.93)
NOT_ORDERER = "not_orderer"
NOT_FOUND = "not_found"


# ==================================================================
# 押せるかどうか
# ==================================================================
def label_refusal(session: Any) -> Optional[Refusal]:
    """Lot印刷が出せない理由(VBA `btnPrint_Click` の冒頭)。"""
    if session.presenter.lot_result is None:
        return Refusal("先にロット検索でロットを確定してください。", NEEDS_LOT)
    return None


def cut_request_refusal(session: Any) -> Optional[Refusal]:
    """切断依頼が出せない理由(VBA `btnCutRequest_Click` の冒頭)。

    プロテック以外は**配置してあること**が前提(切断依頼は実際の配置と
    カット前提タグから集計する。`reports.get_cut_size_info`)。
    「対象が無いので不要」は押したときに知らせる(`build_cut_request`) ──
    対象外のはみ出しを選定ログに出すのが押したときだけのため。
    """
    if session.presenter.lot_result is None:
        return Refusal("先にロット検索でロットを確定してください。", NEEDS_LOT)
    test = _test_lot_refusal(session, "切断依頼")
    if test is not None:
        return test
    if not (session.selected.upper or session.selected.lower):
        return Refusal("先にボードを選定してください。", NEEDS_BOARDS)
    if not session.presenter.protec.is_protec and (
            session.placement is None or not session.placement.placed):
        return Refusal("先に配置を実行してください。", NEEDS_BOARDS)
    return None


# 切断対象(カット前提で実際に切る板)が無いときの案内(VBA `btnCutRequest_Click`)
CUT_NOT_NEEDED = "カット前提のボードがないため、切断依頼は不要です。"


def _cut_targets(session: Any) -> tuple[Any, Any]:
    """上用・下用の切断対象(VBA `CheckCutTargets` を2回)。"""
    placed = session.placement.placed
    return (
        reports.check_cut_targets(session.selected.upper, placed, "上用",
                                  session.product.width, session.product.length),
        reports.check_cut_targets(session.selected.lower, placed, "下用",
                                  session.palette.width, session.palette.length))


# 「丈カットを行いますか」の訊き方。**出す場所は1か所**にする ──
# 画面に書き写すと、条件を直した日に文面だけが古いまま残る。
#
# **3つに分ける。** 以前はブラウザの確認(OK/キャンセル)で訊いて
# いたが、それだと「キャンセル=丈カットなし」になり、**本当にやめたい
# ときの行き先が無かった**(現場の声:「キャンセルを選ぶと普通に
# キャンセルになる。本当にキャンセルしたい時どうするんだ」)。
# やめるのは3つ目の選択肢に分ける
LEN_CUT_TITLE = "丈カットを行いますか？"
LEN_CUT_BODY = "丈方向の合計はパレット内に収まっています。"
LEN_CUT_CHOICES: tuple[dict[str, str], ...] = (
    {"key": "yes", "label": "丈カットあり",
     "note": "幅カットと幅＋丈カットを分けて出力"},
    {"key": "no", "label": "丈カットなし",
     "note": "丈カット分を幅カットにまとめて出力"},
    {"key": "cancel", "label": "キャンセル", "note": "出力しない"},
)


def len_cut_question(session: Any) -> dict:
    """切断依頼の前に訊くこと。**訊かなくてよいときは空の dict。**

    訊く意味があるのは「切るか切らないかを現場が選べる」ときだけです。

        パレット丈を超える … **選択肢が無い**(はみ出したままにはできない)
                             ので訊かずに切る
        製品丈は超えるが
        パレット丈には収まる … 切る余地はあるが必須ではない → 訊く
        製品丈以内           … 丈カットそのものが無い → 訊かない

    この判定ができるのはプロテックだけです。確定値
    (`ProtecCutResult`)が「必須/任意/不要」を持っているためで、通常
    モードは選定明細を走査しないと分からないので従来どおり必ず訊きます
    (VBA `CreateCuttingRequestForm` 冒頭と同じ)。
    """
    presenter = session.presenter
    if not presenter.protec.is_protec:
        # 対象が無ければ訊かない(押すとすぐ「不要」と案内する)
        if session.placement is None or not session.placement.placed:
            return {}
        if sum(t.count for t in _cut_targets(session)) == 0:
            return {}
        return _len_cut_ask()

    protec_result = _protec_result(session)
    if protec_result is None or not protec_result.valid:
        # 確定値が無い。訊いても答えを使う先が無いので訊かない
        return {}
    if protec_result.need_length_cut:
        log.debug("丈カット判定: パレット丈超のため強制的に丈カットあり(確認なし)")
        return {}
    if protec_result.len_cut_optional:
        log.debug("丈カット判定: 製品丈超・パレット内のため任意 → 確認する")
        return _len_cut_ask()
    log.debug("丈カット判定: 製品丈以内のため丈カット不要")
    return {}


def _len_cut_ask() -> dict:
    return {"title": LEN_CUT_TITLE, "body": LEN_CUT_BODY,
            "choices": [dict(c) for c in LEN_CUT_CHOICES]}


def _protec_result(session: Any):
    """プロテック確定値。`build_cut_request` と同じ手順で用意する。

    自動選定の結果があればそこから、手で増減したあとは後付け適用から
    ── **2か所で別々に作らない**(片方だけ古くなる)。
    """
    from .. import board_selection_algorithm as alg

    # 自動選定の結果、または実績から戻した確定値(`session.fixed_protec`)
    fixed = session.fixed_protec()
    if fixed is not None:
        return fixed
    return alg.apply_protec_rules_to_lower_list(
        session.selected.lower, session.product, session.palette,
        is_1p1216=session.presenter.protec.is_1p1216)


def plan_refusal(session: Any) -> Optional[Refusal]:
    """配置図印刷が出せない理由。

    候補を選んだだけでは出せない ── **配置してあること**が前提。
    配置は何度でも試せる操作なので、印刷できる=実際に配置した、まで
    絞っておく(使用実績はこの印刷のタイミングで積む。`board_usage`)。
    """
    if session.presenter.lot_result is None:
        return Refusal("先にロット検索でロットを確定してください。", NEEDS_LOT)
    if session.placement is None or not session.placement.placed:
        return Refusal("先にボードを配置してください。", NEEDS_BOARDS)
    return None


def _test_lot_refusal(session: Any, what: str) -> Optional[Refusal]:
    """テストロット(保守タブで作った確かめ用。`test_lots`)なら断る(VER4.9.6)。"""
    from packaging_tool import test_lots
    lot = session.presenter.lot_result
    if lot is not None and test_lots.is_test_lot(lot.lot.lot_no):
        return Refusal(test_lots.REFUSE_WHY.format(lot=lot.lot.lot_no, what=what), NEEDS_LOT)
    return None


def send_refusal(session: Any) -> Optional[Refusal]:
    """倉庫送信が出せない理由(VBA `btnSendToWarehouse_Click` の検証)。

    1P0113 はパレットを使わないのでパレット未設定でも送れる
    (VBA も `If Not Me.Is1P0113Mode Then` でパレット検証を飛ばす)。

    **EX受注も同じくパレット未設定で送れる。** EXの実データは別の職場から
    別途届き、そちらが優先される。こちらから送るのは「EXである」と
    分かる最小限の合図だけなので、パレットも発注コードも要らない
    (`build_orders` が中身を EX 用に差し替える)。

    **ロット検索なしでも、パレットを一覧から選んでいれば送れる**(`no_lot_draft`)。
    品名・発注コード・単位だけを入れた下書きにし、残りの必須欄は倉庫連携で打つ。
    """
    # **倉庫送信は作業長の端末だけ**(VER4.8.93)。表に作業長が1人もいなければ誰でも
    from packaging_tool import access_control
    if not access_control.can_order(session.presenter.conn):
        return Refusal(access_control.NOT_ORDERER_WHY.format(
            who=access_control.current_identity().label()), NOT_ORDERER)
    if session.presenter.lot_result is None:
        if no_lot_draft(session):
            return None
        if session.presenter.mode_1p0113:
            # 角材・松板はロットの梱包数で数を決める。パレットを選んでも送れないので、パレットの話はしない
            return Refusal("先にロット検索でロットを確定してください。", NEEDS_LOT)
        return Refusal("先にロット検索でロットを確定してください"
                       "(ロット検索なしで送るときは、パレットを一覧から選んでください)。", NEEDS_LOT)

    test = _test_lot_refusal(session, "倉庫送信")
    if test is not None:
        return test

    if session.presenter.is_ex_order:
        return None

    # **蓋(枚)だけでも送れる**(EX・上下共用。`lid_only`)。パレットは要らない
    if lid_only(session):
        return None

    if session.presenter.mode_1p0113:
        m = session.presenter.materials_1p0113
        if not (m.kakuzai.is_ok and m.matsuita.is_ok):
            return Refusal(
                "角材・松板をマスタから引けていません。"
                "製品サイズを設定してから送信してください。", NEEDS_SIZES)
        # **発注コードの無い資材は送らない**(VBA で直した不具合)。
        # マスタの行が見つかってもコードが空だと、発注コード・単位が「---」の
        # まま倉庫に届き、倉庫は何を出せばよいか分からない
        missing = [f"{label}" for hit, label in (
            (m.kakuzai, spk.KAKUZAI_SIZE_LABEL), (m.matsuita, spk.MATSUITA_SIZE_LABEL))
            if not (hit.code or "").strip() or hit.code.strip() == NO_CODE]
        if missing:
            return Refusal(
                "資材マスタに該当がない資材があるため、倉庫に送信できません"
                f"({'・'.join(missing)} の発注コードがありません)。"
                "資材マスタ(松板角材)の丈の範囲とコードを確認してください。", NEEDS_SIZES)
        return None

    if not session.palette.is_set:
        return Refusal("パレットを設定してください。", NEEDS_SIZES)
    if session.pallet_row is None or not session.pallet_row.code:
        # 発注コードはパレット一覧の行にしか無い。未選択だと登録できないので
        # 「必須項目が空です」より具体的に案内する
        return Refusal(
            "パレット一覧から該当行を選んでください。"
            "発注コードと単位は一覧の行から取ります。", NEEDS_SIZES)
    return None


# ==================================================================
# 倉庫送信
# ==================================================================
# EX受注のときに送る品名。**これだけが倉庫側への合図**になる
EX_HINMEI = "EX"

# 発注コードが無いことを表す字(`MaterialHit.full_info` の `CD:---`)
NO_CODE = "---"


def build_orders(session: Any) -> list[dict[str, Any]]:
    """送信する行を組み立てる(VBA `g_SendRows`)。

    通常は1行、1P0113 は角材と松板の2行。前提が満たされていることは
    `send_refusal()` で先に確かめてある。
    """
    if session.presenter.lot_result is None:
        return [_order_no_lot(session)]
    # 蓋(枚)だけ(パレットを決めていない)。EXでも EX の合図ではなく、蓋の1行を送る
    if lid_only(session):
        return [_order_lid_only(session)]
    if session.presenter.is_ex_order:
        # **パレットを選んだなら通常どおり送る**(現場の声:「EXモードでリストのパレットを
        # 何を選んでも品名 EX になる。パレット選択なしで倉庫連携へ移ったときだけ品名 EX、
        # パレットを選んだ場合は通常どおりデータを反映させる」)
        if ex_pallet_chosen(session):
            rows = _build_rows(session)
            for row in rows:
                row["notice"] = " ".join(filter(None, [EX_WITH_PALLET_NOTICE, row.get("notice", "")]))
            return rows
        # **EX受注でパレットを選んでいなければ中身を送らない。** 実データは別の職場から
        # 別途届き、そちらが優先される。こちらから半端な値を送ると突き合わせで
        # 混乱するので、EXだと分かる最小限だけにする。
        #
        # **組み立てたあとに上から潰す**(VBA の `g_SendRows` 上書きと
        # 同じ形)。どの組み立てを通っても最後にここへ来るので、
        # **それぞれの組み立てには一切手を入れない**
        return [_as_ex_order(row) for row in _ex_source_rows(session)]
    return _build_rows(session)


# ロット検索なしで送るときに下書きへ添える一言
NO_LOT_NOTICE = ("ロット検索をしていないので、品名・発注コード・単位だけを入れました。"
                 "LotNo・発注数などの必須の欄は打ち込んでください(この下書きはどの欄も打ち直せます)。")


def no_lot_draft(session: Any) -> bool:
    """ロット検索なしで、パレットを一覧から選んでいるか(発注コードのある行)。

    現場の声:「LOT検索なしで資材選択しても資材連携できるようにしてほしい。パレット自体は
    製品サイズを入力して検索しパレット決定はする。LOTデータなしでもここで資材連携に品名と
    発注コードは展開できるはず。残りの必須欄は自分で埋める方式になる」
    1P0113(角材・松板)はロットの梱包数から数を決めるので、ロットが要る。
    """
    return (session.presenter.lot_result is None and not session.presenter.mode_1p0113
            and session.palette.is_set and session.pallet_row is not None
            and bool((session.pallet_row.code or "").strip()))


def _order_no_lot(session: Any) -> dict[str, Any]:
    """ロット検索なしの下書き。品名・発注コード・単位だけ入れ、ロットから来る欄は空にする。

    幅・丈は**ロットの板の寸法**の欄(`_common`)なので、製品サイズやパレットの寸法では埋めない。
    `no_lot` は倉庫連携が「下書きでも打ち直せる」「作業中のロットと照らさない」と決める印
    (サーバが預かっている下書きの方を見る。画面から届いた印は信じない)。
    """
    row = session.pallet_row
    return {
        "lot_no": "",
        "hinmei": lot_service.build_hinmei(
            row.industry, row.symbol, session.palette.width, session.palette.length),
        "hatchu_code": row.code,
        "tani": row.unit,
        "hatchu_suu": "",
        "zaisitu": "", "choshitu": "", "atu": "", "haba": "", "take": "",
        "nounyusaki": "", "yoto_code": "", "juchu_no": "", "lot_orders": "",
        # 在庫の確かめ(同じ幅×丈の在庫を引くか)はロットが無くても使える
        "pallet_width": session.palette.width,
        "pallet_length": session.palette.length,
        "no_lot": True,
        "notice": NO_LOT_NOTICE,
    }


# EXモードでパレットを選んで送るときに下書きへ添える一言
EX_WITH_PALLET_NOTICE = ("EXオーダーですが、パレットを選んだので品名・発注コード・発注数を通常どおり送ります"
                         "(EXの合図だけを送るときは、パレットを選ばずに倉庫送信してください)。")


def ex_pallet_chosen(session: Any) -> bool:
    """EXモードで、パレットを一覧から選んでいるか(発注コードのある行)。1P0113 はパレットを使わない。"""
    return not session.presenter.mode_1p0113 and _pallet_chosen(session)


def _build_rows(session: Any) -> list[dict[str, Any]]:
    if session.presenter.mode_1p0113:
        return _orders_1p0113(session)
    order = _order_normal(session)
    notice = draft_notice(session, order)
    sheet = lid_row(session)
    if sheet is not None:
        notice = " ".join(filter(None, [LID_NOTICE, notice]))
    if notice:
        order["notice"] = notice
    if sheet is None:
        return [order]
    return [order, _order_sheet(order, sheet)]


# パレット(台)と蓋(枚)を一緒に送るときに下書きへ添える一言(EX・上下共用)
LID_NOTICE = ("パレット(台)と蓋(枚)を2行まとめて送ります(1行目が台、2行目が枚)。"
                   "蓋の発注数は入れていないので、「次へ」で2行目に移って入れてください。")


def lid_row(session: Any) -> Any:
    """「蓋選択」(EX・上下共用)で選んだ蓋(枚の行。`SelectionSession.pick_lid`)。無ければ None。

    パレット(台)を一覧から選んでいて(発注コードのある行)、蓋にも発注コードがあるときだけ。
    パレットを選んでいなければ、蓋だけの1行を送る(`lid_only`)。
    """
    sheet = getattr(session, "lid_row", None)
    row = session.pallet_row
    if (not session.presenter.lid_mode
            or sheet is None or not (sheet.code or "").strip()
            or row is None or (row.unit or "").strip() != "台" or not (row.code or "").strip()):
        return None
    return sheet


# 蓋(枚)だけを送るときに下書きへ添える一言
LID_ONLY_NOTICE = ("蓋(枚)だけを送ります(パレットは選んでいません)。"
                   "蓋の発注数は入れていないので入れてください。"
                   "パレットも送るときは、資材選択で台の行を「パレット決定」してから倉庫送信してください。")


def lid_only(session: Any) -> bool:
    """蓋(枚)だけを送るか。蓋を選べるモード(EX・上下共用)で、蓋を選んでいて、パレットを一覧から選んでいない。

    現場の声:「EXも上下共用モードも台だけの発注も可能にしてくださいね。枚だけでも当然できるように」。
    """
    sheet = getattr(session, "lid_row", None)
    return (session.presenter.lot_result is not None and session.presenter.lid_mode
            and sheet is not None and bool((sheet.code or "").strip())
            and not _pallet_chosen(session))


def _pallet_chosen(session: Any) -> bool:
    """パレットを一覧から選んでいるか(発注コードのある行)。"""
    return (session.palette.is_set and session.pallet_row is not None
            and bool((session.pallet_row.code or "").strip()))


def _order_lid_only(session: Any) -> dict[str, Any]:
    """蓋(枚)だけの1行。ロット・納入先・オーダーの欄はパレットのときと同じ(`_common`)。

    **発注数は入れない**(パレットの梱包数と同じとは限らない)。パレットの寸法(`pallet_width`)は
    持たせない ── 持たせると、簡易在庫のパレットの在庫を「在庫分を引きますか?」と聞いたり、
    オーダーの梱包数で発注数を入れ直したりしてしまう。
    """
    sheet = session.lid_row
    return {
        "lot_no": session.presenter.lot_result.lot.lot_no,
        "hinmei": lot_service.build_hinmei(sheet.industry, sheet.symbol, sheet.width, sheet.length),
        "hatchu_code": sheet.code,
        "tani": sheet.unit,
        "hatchu_suu": "",
        **_common(session),
        "notice": LID_ONLY_NOTICE,
    }


def _order_sheet(order: dict[str, Any], sheet: Any) -> dict[str, Any]:
    """パレット(台)と一緒に送る蓋(枚)の行。ロット・納入先・オーダーの欄は台の行と同じ。

    品名・発注コード・単位は蓋の行から。**発注数は入れない** ── 台の数(梱包数)と
    同じとは限らないので、決めつけずに倉庫連携で入れてもらう。
    """
    return {
        **order,
        "hinmei": lot_service.build_hinmei(sheet.industry, sheet.symbol, sheet.width, sheet.length),
        "hatchu_code": sheet.code,
        "tani": sheet.unit,
        "hatchu_suu": "",
        "pallet_width": sheet.width,
        "pallet_length": sheet.length,
        "notice": "",
    }


# ------------------------------------------------------------------
# オーダー(受注番号)。同じロットでもオーダーごとに資材が違うことがある
# ------------------------------------------------------------------
JOIN = "・"


def order_choice(session: Any) -> Optional[dict[str, Any]]:
    """このロットのオーダーと、発注の納入先にするオーダー(代表)。オーダーが無ければ None。

    代表は**ロット検索で選んだオーダー**(`WorkContext.picked_order`)。選んでいなければ、
    ロットを開いたときに受注情報に出たオーダー(`odr.order_no`。以前からの納入先と同じ)。
    梱包数はオーダーごと(`lot_service.packages_by_order`)。計算できなければ `None` と理由。
    """
    result = session.presenter.lot_result
    if result is None or not getattr(result, "found", False):
        return None
    orders = list(dict.fromkeys(row.order_no for row in result.hiki if row.order_no))
    if not orders:
        return None
    picked = work_context.get_context().picked_order
    by_user = picked in orders
    if not by_user:
        picked = result.odr.order_no if result.odr.order_no in orders else orders[0]
    counts, reason = lot_service.packages_by_order(result)
    return {
        "picked": picked,
        "picked_by_user": by_user,
        "reason": reason,
        "orders": [{"order_no": o,
                    "delivery": result.odr.delivery_names.get(o, "").strip(),
                    "packages": counts.get(o) if counts is not None else None,
                    "picked": o == picked}
                   for o in orders],
    }


def order_fields(choice: Optional[dict[str, Any]], included: Optional[list[str]] = None
                 ) -> dict[str, Any]:
    """発注の行に入れるオーダーの値(受注番号・ロットの受注)。`included` が無ければ既定。

    既定: ロット検索でオーダーを選んだならそのオーダーだけ、選んでいなければ全オーダー
    (発注数はロット全体のまま。以前と同じ)。代表は必ず先頭に入れる。
    """
    if not choice:
        return {"juchu_no": "", "lot_orders": ""}
    every = [o["order_no"] for o in choice["orders"]]
    if included is None:
        included = [choice["picked"]] if choice["picked_by_user"] else every
    keep = [choice["picked"]] + [o for o in every if o in included and o != choice["picked"]]
    return {"juchu_no": JOIN.join(keep), "lot_orders": JOIN.join(every), "included": keep}


def packages_for(choice: Optional[dict[str, Any]], included: list[str]) -> Optional[int]:
    """含めたオーダーの梱包数の合計。どれかが計算できなければ None。"""
    if not choice:
        return None
    counts = {o["order_no"]: o["packages"] for o in choice["orders"]}
    if any(counts.get(o) is None for o in included):
        return None
    return sum(counts[o] for o in included)


def delivery_of(choice: Optional[dict[str, Any]]) -> Optional[str]:
    """代表のオーダーの納入先。分からなければ None(呼ぶ側は今までの値を使う)。"""
    if not choice:
        return None
    return next((o["delivery"] for o in choice["orders"] if o["picked"]), None)


def draft_notice(session: Any, order: dict[str, Any]) -> str:
    """送る前に知らせること。**納入先の違う引当が混ざっているとき**(VBA で足した案内)。

    倉庫へ送る納入先は1つ(代表のオーダーのもの。`order_choice`)。以前は「先頭の引当」と
    書いていたが、実際は受注番号のいちばん小さいオーダーで、ロット検索で選んでも変わらなかった。
    ほかのオーダーを一緒に送るかは、倉庫連携の「一緒に送るオーダー」で選ぶ。
    """
    names = lot_service.hiki_delivery_names(session.presenter.lot_result)
    if len(names) < 2:
        return ""
    choice = order_choice(session)
    which = "ロット検索で選んだ" if choice and choice["picked_by_user"] else "受注情報に出ている"
    picked = choice["picked"] if choice else ""
    return ("このロットには納入先の違う引当があります(" + "・".join(names) + ")。"
            f"倉庫には 納入先: {order.get('nounyusaki') or '---'}({which}オーダー {picked})"
            " で送ります。ほかのオーダーを一緒に送るかは下の「一緒に送るオーダー」で選んでください。")


def _ex_source_rows(session: Any) -> list[dict[str, Any]]:
    """EX受注で土台にする行。中身は `_as_ex_order` が潰すので、器だけでよい。

    **パレットを決めずに送れるのがEXの要点**(`send_refusal`)なので、
    通常の組み立て(`_order_normal`)はそのままでは通らない ── あちらは
    品名と発注コードをパレット一覧の行から作るため、行が無ければ落ちる。
    パレットまで決めてあるならその組み立てを通し、決めていなければ
    ロットと寸法だけの器を作る。**どちらの組み立ても書き換えない。**
    """
    if session.presenter.mode_1p0113:
        return _orders_1p0113(session)
    if session.palette.is_set and session.pallet_row is not None:
        return [_order_normal(session)]
    return [{"lot_no": session.presenter.lot_result.lot.lot_no, **_common(session)}]


def _as_ex_order(row: dict[str, Any]) -> dict[str, Any]:
    """1行をEX受注の送信内容にする。

    発注コード・単位・発注数は空、品名は `EX` 固定。ロット番号と寸法は
    残す ── **どのロットのEXなのかが分からないと、届いた側で
    突き合わせられない。**
    """
    return {**row,
            "hinmei": EX_HINMEI,
            "hatchu_code": "",
            "tani": "",
            "hatchu_suu": "",
            # 受け側(倉庫連携の下書き)が発注数の必須検査を外すための印。
            # 文言から推し量らせない(`hinmei == "EX"` で判定しない)
            "is_ex_order": True}


def _common(session: Any) -> dict[str, Any]:
    """通常と1P0113で共通の欄。

    幅・丈は**ロットの板幅・板丈**(VBA `GetLblLotCaption(5)/(6)`)。
    製品サイズはパレットに載せる都合で回転していることがあり、
    それを送ると倉庫側に板の寸法が入れ替わって伝わる。
    """
    result = session.presenter.lot_result
    lot, odr = result.lot, result.odr
    choice = order_choice(session)
    fields = order_fields(choice)
    return {
        "zaisitu": lot.zaishitsu,
        "choshitu": lot.choshitsu,
        "atu": lot_service.format_thickness(lot.thickness),
        "haba": lot_service.format_dimension(lot.width),
        "take": lot_service.format_dimension(lot.length),
        # **納入先は代表のオーダーのもの**(ロット検索で選んだオーダー。選んでいなければ
        # 受注情報に出たオーダー = 以前と同じ)。以前は選んでも変わらなかった(現場の声)
        "nounyusaki": delivery_of(choice) or odr.delivery_name,
        "yoto_code": lot.yoto_code,
        "juchu_no": fields["juchu_no"],
        "lot_orders": fields["lot_orders"],
    }


def _order_normal(session: Any) -> dict[str, Any]:
    result = session.presenter.lot_result
    lot = result.lot
    row = session.pallet_row

    hinmei = lot_service.build_hinmei(
        row.industry, row.symbol, session.palette.width, session.palette.length)
    # 発注数は梱包数の見積り。計算不可(-1)や0のときは空欄にする(VBA踏襲)
    packages = lot_service.calc_total_packages(result)
    # ロット検索でオーダーを選んだなら、そのオーダーの梱包数(まとめるオーダーは倉庫連携で選ぶ)
    choice = order_choice(session)
    if choice and choice["picked_by_user"]:
        picked = packages_for(choice, [choice["picked"]])
        packages = picked if picked is not None else -1
    return {
        "lot_no": lot.lot_no,
        "hinmei": hinmei,
        "hatchu_code": row.code,
        "tani": row.unit,
        "hatchu_suu": str(packages) if packages > 0 else "",
        **_common(session),
        # パレットの寸法。**送る欄ではない**(幅・丈はロットの板の寸法)。倉庫連携が
        # 同じ幅×丈の在庫を探して「在庫分を引きますか?」を出すのに使う(`stock_reserve`)
        "pallet_width": session.palette.width,
        "pallet_length": session.palette.length,
    }


def _orders_1p0113(session: Any) -> list[dict[str, Any]]:
    """VBA `btnSendToWarehouse_Click` の1P0113分岐(2行)。

    品名・発注コード・単位は `MaterialHit.full_info` から切り出す。
    **品名に入る丈はマスタの丈帯**(例 "1001-1999")で、実際の切断長では
    ない。発注コードが帯ごとに分かれているため帯の表記で足りる、という
    VBA側の判断をそのまま引き継いでいる。
    """
    lot = session.presenter.lot_result.lot
    materials = session.presenter.materials_1p0113
    qty = session.qty_1p0113
    common = _common(session)

    rows = []
    for hit, size_label, count in (
        (materials.kakuzai, spk.KAKUZAI_SIZE_LABEL, materials.kakuzai_count(qty)),
        (materials.matsuita, spk.MATSUITA_SIZE_LABEL, materials.matsuita_count(qty)),
    ):
        info = hit.full_info
        rows.append({
            "lot_no": lot.lot_no,
            "hinmei": f"{size_label} 丈:{spk.parse_info(info, '丈')}",
            "hatchu_code": spk.parse_info(info, "CD"),
            "tani": spk.parse_info(info, "単位"),
            "hatchu_suu": str(count),
            **common,
        })
    return rows


# ==================================================================
# 帳票
# ==================================================================
def _pallet_info(session: Any) -> tuple[str, str, str, str]:
    """一覧の選択行から (業界, 記号, 発注コード, 単位) を採る。

    記号は `FilterPalSym` 相当のフィルタを通す(G1/G2/A2〜A8は落とす)。
    未選択なら全部空で、単位だけ既定の「台」にする(VBA踏襲)。
    """
    row = session.pallet_row
    if row is None:
        return "", "", "", "台"
    return (row.industry, lot_service.filter_pallet_symbol(row.symbol),
            row.code, row.unit or "台")


def _package_count(session: Any) -> int:
    """梱包数。計算不可(-1)は0扱いにする(VBA踏襲)。"""
    result = session.presenter.lot_result
    if result is None:
        return 0
    count = lot_service.calc_total_packages(result)
    if count < 0:
        reason = lot_service.calc_total_packages_reason(result)
        session.presenter.user_log.log(f"梱包数:計算不可({reason})")
        return 0
    return count


def build_label(session: Any) -> printing.Report:
    """Lot印刷(VBA `btnPrint_Click` → `CreateLabelLayout`)。"""
    presenter = session.presenter
    # 1P0113は印刷直前に資材を引き直す(VBA `CreateLabelLayout` の冒頭)
    if presenter.mode_1p0113:
        session.reload_1p0113_materials()

    result = presenter.lot_result
    lot, odr, hiki = result.lot, result.odr, result.hiki
    industry, symbol, code, unit = _pallet_info(session)
    # **上下共用は台(下)と蓋(上)で1組**(VER4.8.140。現場の声「上下共用モード発火で 台 は 組 に変更」)
    if presenter.is_shared_board_mode and unit == "台":
        unit = "組"
    materials = presenter.materials_1p0113
    qty = session.qty_1p0113

    data = reports.LabelData(
        # 紙面で直した内容(別のロットを検索するまで残る)
        edits=session.edits_for(REPORT_LABEL),
        lot_no=lot.lot_no,
        vc_front=odr.vc_front, vc_back=odr.vc_back,
        thickness=lot.thickness, width=lot.width, length=lot.length,
        pallet_width=str(session.palette.width) if session.palette.is_set else "",
        pallet_length=str(session.palette.length) if session.palette.is_set else "",
        pallet_industry=industry, pallet_symbol=symbol,
        total_packages=_package_count(session),
        pallet_unit=unit, pallet_code=code,
        yoto_code=lot.yoto_code, yoto_name=lot.yoto_name,
        zaishitsu=lot.zaishitsu, choshitsu=lot.choshitsu,
        order_thickness=lot_service.format_thickness(lot.order_thickness),
        order_width=lot_service.format_dimension(lot.order_width),
        order_length=lot_service.format_dimension(lot.order_length),
        delivery_name=odr.delivery_name, customer_name=odr.customer_name,
        ship_to_name=odr.ship_to_name,
        delivery_comment=odr.delivery_comment,
        factory_comment=odr.factory_comment,
        # 見出しは先頭行の種別で決まる(印刷は全行を同じ見出しで並べる)
        hiki_header=reports.hiki_header_for(hiki[0].type_flag if hiki else ""),
        hiki_rows=[(r.display_value, r.hiki_no, r.order_no) for r in hiki],
        is_1p0113=presenter.mode_1p0113,
        kakuzai_count_caption=spk.kakuzai_count_caption(materials.kakuzai_count(qty)),
        matsuita_count_caption=spk.matsuita_count_caption(materials.matsuita_count(qty)),
        kakuzai_size=materials.kakuzai_label,
        matsuita_size=materials.matsuita_label,
        kakuzai_cell=materials.kakuzai.cell_text,
        matsuita_cell=materials.matsuita.cell_text,
    )
    return reports.build_label_report(data)


def build_cut_request(session: Any, *, use_len_cut: bool = True) -> tuple[
        Optional[printing.Report], Optional[Refusal]]:
    """切断依頼(VBA `btnCutRequest_Click` → `CreateCuttingRequestForm`)。

    カットが1つも無ければ帳票にならない。**それは失敗ではない**ので、
    理由を添えて返す(押した人には「不要だった」と分かる必要がある)。

    プロテック以外は配置とカット前提タグから集計する(VBA 側の全面
    差し替え)。先に対象を数え(`check_cut_targets`)、対象外のはみ出しは
    選定ログへ、対象が0枚なら「不要」と案内して止める。以前は選定の
    カット辞書を見ていたので、別案で配置すると直前の通常選定のカットが
    載っていた。

    プロテックは配置を実行していなくても押せるため `session.placement`
    には頼れない。`place_boards` と同じ手順(`select_result` があれば
    そこから、手動で増減した後なら後付け適用)を、ここでも独立して
    行い、`ProtecCutResult` を用意する。

    `use_len_cut`(既定True)は、VBA側で追加された「丈カットを行いますか」
    という確認(押した人が選ぶ)に対応する。Falseなら丈カット分を
    幅カットのみへ合算して出す(`reports.get_cut_size_info`/
    `reports.protec_cut_size_info` の同名パラメータ参照)。
    """
    from .. import user_settings

    presenter = session.presenter
    lot = presenter.lot_result.lot

    if presenter.protec.is_protec:
        # プロテックは上下を分けず、選定(または手動追加後の後付け)が
        # 確定させた `ProtecCutResult` をそのまま表示するだけ
        # (`reports.protec_cut_size_info` のdocstring参照)。
        protec_result = _protec_result(session)
        upper = reports.protec_cut_size_info(protec_result, use_len_cut=use_len_cut)
        lower = reports.CutSizeInfo()
    else:
        ulog = presenter.user_log
        targets = _cut_targets(session)
        for t in targets:
            for line in t.others:
                ulog.log(line)
        if sum(t.count for t in targets) == 0:
            ulog.log("[切断依頼] カット前提のボードがないため、切断依頼は不要です")
            return None, Refusal(CUT_NOT_NEEDED, NOT_FOUND)
        placed = session.placement.placed
        upper = reports.get_cut_size_info(
            session.selected.upper, placed, "上用",
            session.product.width, session.product.length,
            use_len_cut=use_len_cut, warn=ulog.log)
        lower = reports.get_cut_size_info(
            session.selected.lower, placed, "下用",
            session.palette.width, session.palette.length,
            use_len_cut=use_len_cut, warn=ulog.log)

    if not any((upper.size_width_only, upper.size_both,
                lower.size_width_only, lower.size_both)):
        return None, Refusal(
            "カットが必要なボードはありません。"
            "(選定結果に幅カット・丈カットの記録がないため依頼は不要です)",
            NOT_FOUND)

    data = reports.CutRequestData(
        # 紙面で直した内容(別のロットを検索するまで残る)
        edits=session.edits_for(REPORT_CUT),
        lot_no=lot.lot_no,
        position=user_settings.get_position(),
        board_type=session.board_type,
        thickness=lot.thickness, width=lot.width, length=lot.length,
        pallet_width=str(session.palette.width) if session.palette.is_set else "",
        pallet_length=str(session.palette.length) if session.palette.is_set else "",
        total_packages=_package_count(session),
        is_protec=presenter.protec.is_protec,
        upper=upper, lower=lower,
    )
    return reports.build_cut_request_report(data), None


def cut_request_summary(session: Any) -> str:
    """倉庫へ送る切断依頼の一行(一覧に出す)。「ハードボード / 製品 111.2×1362×2534 / パレット 1150×2650」。

    製品は**紙面の「製品サイズ」と同じ**(ロットの厚×幅×丈)。一覧と紙面で違う数を出さない。
    """
    def num(value: Any) -> str:
        try:
            return f"{float(value):g}"
        except (TypeError, ValueError):
            return str(value or "")

    lot = session.presenter.lot_result.lot
    parts = []
    if session.board_type:
        parts.append(str(session.board_type))
    if session.presenter.protec.is_protec:
        parts.append("プロテック")
    parts.append(f"製品 {num(lot.thickness)}×{num(lot.width)}×{num(lot.length)}")
    if session.palette.is_set:
        parts.append(f"パレット {session.palette.width}×{session.palette.length}")
    return " / ".join(parts)
