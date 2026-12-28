"""設定画面

**この端末の設定をここに集める。** 取り込み元の置き場所・起動時の
自動取り込み・拠点・包装仕様書のURL・ロット一覧のよく使う条件。
取り込みと書き戻しの実行もここから行う。

以前は置き場所が「データ」画面、拠点が資材選択と棚検索の中にあった。
どこで何が変えられるのかを探すこと自体が手間で、変えたつもりで
変わっていない事故も起きる。

【進捗はプロセス側が持つ】
**ブラウザを閉じても取り込みは続く**(基盤仕様書 2.9)ので、進捗は
`packaging_tool/jobs.py` が持ち、画面は見に行くだけ。開き直しても、
別のタブから見ても、同じものが見える。

【フォルダの「参照...」について】
ブラウザのファイル選択ダイアログは**クライアント側**のパスしか返さない
ので、サーバ(=このPC)から見たフォルダは選べない。代わりに
`GET /api/fs/list` がサーバ側のフォルダを一覧する。直接書いてもよく、
保存すると即座に「そのフォルダで何が見つかったか」を出す。
"""
from __future__ import annotations

from flask import Blueprint, Response, jsonify, render_template, request

from packaging_tool import data_sync, db, jobs, modes, source_db, trace_log
from packaging_tool.logging_utils import get_logger
from packaging_tool.presenters import settings as settings_presenter
from packaging_tool.presenters import fs_browse
from packaging_tool.presenters import master as master_presenter

from .. import current_mode, get_db
from ..shell import shell_context

log = get_logger("app.routes.settings")

bp = Blueprint("settings", __name__)


def _caught_up_db():
    """手元のDB。**共有が変わっていれば、先に取り込み直してから渡す。**

    ボード人気度は全端末の「使用する」を合計した数で、ほかの端末の分は
    取り込むまで手元に無い。見る前・書き出す前に追いつく。変わって
    いなければファイルの姿を見るだけで帰り、届かなければ手元の数で出す。
    """
    conn = get_db()
    try:
        from packaging_tool import data_sync
        # **待つのは上限まで**(VER4.8.115)。共有が遅いと設定画面そのものが開けなかった
        # (ログも見られない)。間に合わなければ手元の数で出し、取り込みは背景で続く
        data_sync.catch_up(data_sync.SETTINGS_WAIT_SEC, conn=conn)
    except Exception:                               # noqa: BLE001 - 画面は止めない
        log.exception("設定画面の前の取り込み直しに失敗(手元の数で出します)")
    return conn


@bp.get("/settings")
def page():
    # 共有フォルダの確認を先に始めておく(発注の取り込み直しを待つ間に進む。VER4.8.115)
    settings_presenter.start_shared_check()
    view = settings_presenter.build(_caught_up_db(), _startup_modes())
    registry = jobs.get_registry()
    # `?tab=` で面を名指しできる(帯のモード表示から「この端末の権限」
    # へ直接連れて行くため)。JS を待たずに最初の描画から正しい面が
    # 開くよう、サーバ側でも同じ既定を選ぶ(`tabs.js` と揃える)
    requested_tab = request.args.get("tab", "")
    valid_tabs = {key for key, _ in settings_presenter.TABS}
    default_tab = requested_tab if requested_tab in valid_tabs else settings_presenter.DEFAULT_TAB
    return render_template(
        "settings.html",
        view=view,
        # マスタ管理の面。**ここでは共有フォルダに触らない** ── 設定を
        # 1つ変えたいだけの人まで、19テーブルを数え終わるのを待つことに
        # なる。中身はその面を開いたときに読む(`/api/master/browse`)
        master=master_presenter.to_dict(master_presenter.frame(get_db())),
        targets=settings_presenter.TARGETS,
        suffixes=" / ".join(source_db.SUFFIXES),
        level_label=settings_presenter.LEVEL_LABEL,
        tabs=settings_presenter.TABS,
        default_tab=default_tab,
        # 保存場所の面(このPCだけ / 全PC共通)。いまの設定から引く
        storage=settings_presenter.storage_places(),
        # ログの面(出力先)。エラー記録は面を開いたときに読む
        logs=trace_log.state(),
        # **面の印も初回から出す。** 開いていない面の問題を、JSが動くのを
        # 待たずに読めるようにする
        tab_badges=settings_presenter.tab_badges(view),
        # 取り込み元の面の見出しと、何が要確認か
        source_state=settings_presenter.source_state(view),
        # 初回の描画をJSに任せない。開いた瞬間に読める
        state=settings_presenter.to_dict(view),
        job_state=settings_presenter.jobs_dict(registry),
        **shell_context("settings",
                        badges={"settings": _badge(view)}),
    )


def _badge(view) -> tuple[str, str, str]:
    """レールに出す印。行く前に「その先に何があるか」を示す。3つ目は印に指を置くと出る中身。"""
    badge = settings_presenter.rail_badge(view)
    return (badge["text"], badge["kind"], badge["title"])


@bp.get("/api/settings/state")
def state():
    """いまの状態。`?fresh=1`(「状態を再確認」)は、走っている確認が終わってから確かめ直す。"""
    fresh = request.args.get("fresh") == "1"
    return jsonify(settings_presenter.to_dict(
        settings_presenter.build(get_db(), _startup_modes(), fresh=fresh)))


def _startup_modes() -> tuple[str, ...]:
    """**起動したときに使えた、開き直しが要るモード。**

    画面(登録するURL)を起動時の権限で決めているのは
    `app.GATED_MODES` のモードだけ。それ以外は要求のたびに権限を見るので、
    あとから足してもその場で使える ── 全部のモードを返すと、開き直しが
    要らないモードにまで「開き直してください」と出る(現場の指摘:
    「なぜ開きなおしが要るんですか 面倒ですよ」)。

    ここで **GATED_MODES に無いモードは「起動時にもあった」ことにする**。
    そうすれば `_access_section` の突き合わせに引っかからない。
    """
    from flask import current_app
    from .. import GATED_MODES
    grant = current_app.config.get("STARTUP_GRANT")
    startup = set(grant.allowed_modes()) if grant is not None else set()
    # 開き直しが要らないモードは、いま使えるなら起動時にもあった扱い
    startup |= {m.key for m in modes.ALL if m.key not in GATED_MODES}
    return tuple(m.key for m in modes.ALL if m.key in startup)


@bp.post("/api/settings/save")
def save():
    """設定を保存する。**本文に入っている項目だけ**を触る。

    一部だけ送られてきたときに、送っていない項目を消さないため。
    保存しただけで終わらせず、その設定で何が見つかるかまで返す ──
    「保存しました」だけでは、直ったのかどうかが分からない。
    """
    body = request.get_json(silent=True) or {}

    def pick(key):
        return str(body[key]) if key in body else None

    result = settings_presenter.save(
        master_dir=pick("master_dir"),
        lot_dir=pick("lot_dir"),
        lot_dir2=pick("lot_dir2"),
        # 2つ目のファイル名 {表: 名前}。送られたときだけ触る
        lot_files2=body["lot_files2"] if "lot_files2" in body else None,
        # LS4LOT の1つ目の置き場所・ファイル名(VER4.8.78。2つ目の名前は lot_files2 の中)
        ls4_dir=pick("ls4_dir"),
        ls4_name=pick("ls4_name"),
        # 日報データの置き場所(VER4.9.8。予定ロットを日報から作業済みにする)
        nippou_dir=pick("nippou_dir"),
        kanban_dir=pick("kanban_dir"),
        threshold_dir=pick("threshold_dir"),
        # 倉庫連携の発注CSVの出力先(パスワードは要らない)
        order_csv_dir=pick("order_csv_dir"),
        auto_import=bool(body["auto_import"]) if "auto_import" in body else None,
        spec_url=pick("spec_sheet_url"),
        position=pick("position"),
        # 置き場所を**変えるとき**だけ要る。値は保存も応答もしない
        password=pick("password"),
        # 拠点はマスタ(BoardMaster のデータラベル「拠点〇〇」)でも足せるので、確かめるのに要る
        conn=get_db())
    if not result.ok:
        # 断りの種別を HTTP に写す(設計.md §1)。
        #   400 … 入力の形が違う。**サーバの状態は動いていない**
        #   403 … 管理者パスワードが要る / 合っていない
        status = (403 if result.reason == settings_presenter.REFUSE_NEED_PASSWORD
                  else 400)
        return jsonify(_error(result.reason, result.message)), status

    log.info("設定を保存しました: %s", ", ".join(sorted(body)))
    # 置き場所を変えた直後。**変える前に始まった確認の答えを使わない**(VER4.8.115)
    state = settings_presenter.to_dict(
        settings_presenter.build(get_db(), _startup_modes(), fresh=True))
    state["message"] = result.message
    return jsonify(state)


@bp.post("/api/settings/admin-password")
def change_admin_password():
    """管理者パスワードを変える。**値は保存も応答もしない**(撹拌して持つ)。

    実績パターンの保存ボタンを誤って押されないためのUIガードで、
    誰がその端末を使えるかは `アクセス権限` マスタが決める
    (`packaging_tool/admin_password.py`)。
    """
    from packaging_tool import admin_password

    body = request.get_json(silent=True) or {}
    if body.get("reset"):
        result = admin_password.reset(str(body.get("current", "")))
    else:
        result = admin_password.change(str(body.get("current", "")),
                                       str(body.get("new", "")),
                                       str(body.get("confirm", "")))
    if not result.ok:
        # 入力の形の誤り。**サーバの状態は動いていない**
        return jsonify(_error(result.reason, result.message)), 400
    state = settings_presenter.to_dict(
        settings_presenter.build(get_db(), _startup_modes()))
    state["message"] = result.message
    return jsonify(state)


# ------------------------------------------------------------------
# 配布設定(`packaging_tool/distribution.py`)。どれも管理者パスワードが要る
# ------------------------------------------------------------------
def _distribution_reply(result):
    from packaging_tool import distribution
    if not result.ok:
        status = 403 if result.reason == distribution.REFUSE_NEED_PASSWORD else 400
        if result.reason == distribution.REFUSE_FAILED:
            status = 500
        return jsonify(_error(result.reason, result.message)), status
    state = settings_presenter.to_dict(
        settings_presenter.build(get_db(), _startup_modes()))
    state["message"] = result.message
    return jsonify(state)


@bp.post("/api/settings/distribution/export")
def export_distribution():
    """この端末のいまの設定を、配布設定として書き出す。"""
    from packaging_tool import distribution
    body = request.get_json(silent=True) or {}
    items, maps = body.get("items"), body.get("maps")
    if not isinstance(items, list) or not isinstance(maps, list) \
            or not all(isinstance(x, str) for x in items + maps):
        return jsonify(_error("bad_input", "入れる項目の形が違います。")), 400
    return _distribution_reply(distribution.export(
        str(body.get("password", "")), items, maps))


@bp.post("/api/settings/distribution/remove")
def remove_distribution():
    from packaging_tool import distribution
    body = request.get_json(silent=True) or {}
    return _distribution_reply(distribution.remove(str(body.get("password", ""))))


@bp.post("/api/settings/distribution/reapply")
def reapply_distribution():
    """置いてある配布設定を読み込み直す(配置図も上書き)。"""
    from packaging_tool import distribution
    body = request.get_json(silent=True) or {}
    return _distribution_reply(distribution.reapply(str(body.get("password", ""))))


@bp.post("/api/settings/lot-filter/delete")
def delete_lot_filter():
    """ロット一覧の「よく使う条件」を消す。"""
    name = str((request.get_json(silent=True) or {}).get("name", ""))
    result = settings_presenter.delete_lot_filter(name)
    if not result.ok:
        return jsonify(_error(result.reason, result.message)), 400
    state = settings_presenter.to_dict(
        settings_presenter.build(get_db(), _startup_modes()))
    state["message"] = result.message
    return jsonify(state)


@bp.post("/api/settings/board-usage/export")
def export_board_usage():
    """ボード人気度をCSVに書き出す。`{"dir": "..."}`(省略可)。

    渡した書き出し先はそのまま設定として覚えるので、次からは空で
    押せば同じ場所に出る。**書いた場所を必ず返す** ── 書き出しで
    いちばん困るのは「書けたのに、どこにあるか分からない」。
    """
    raw = (request.get_json(silent=True) or {}).get("dir", "")
    # **文字列でなければ断る。** 以前は何でも `str()` していたので、
    # 一覧 `[1, 2]` や `None` がそのまま**フォルダ名になって作られて**
    # いた(相対の道はアプリのフォルダ基準なので、アプリの隣に
    # `[1, 2]` `None` `True` … が並ぶ)。画面は必ず文字列を送るので、
    # それ以外が来たら誤りとして返す
    if raw is None:
        raw = ""
    if not isinstance(raw, str):
        return jsonify(_error("bad_dir",
                              "書き出し先はフォルダの道(文字)で指定してください")), 400
    result = settings_presenter.export_board_usage(_caught_up_db(), raw)
    if not result.ok:
        return jsonify(_error(result.reason, result.message)), 400
    state = settings_presenter.to_dict(
        settings_presenter.build(get_db(), _startup_modes()))
    state["message"] = result.message
    return jsonify(state)


# ------------------------------------------------------------------
# 長時間処理
# ------------------------------------------------------------------
@bp.get("/api/fs/list")
def fs_list():
    """サーバから見えるフォルダの一覧(§7.2)。

    返すのは**フォルダの名前**と、そこにある **取り込み元ファイルの名前**だけ。
    ファイルの中身は返さない ── 読み取り口をここに作らない。

    一覧そのものが目的なので「上のフォルダへ行かせない」たぐいの制限は
    付けない(それでは置き場所を探せない)。守りは `app/__init__.py` の
    127.0.0.1 バインド + 起動トークン + Host検証 + 同一オリジン確認。
    """
    view = fs_browse.browse(request.args.get("path", ""),
                            access=request.args.get("access") == "1")
    return jsonify(fs_browse.to_dict(view))


@bp.post("/api/settings/import")
def start_import():
    """`{"target": "all" | "master" | "lot"}`。"""
    # **文字列にしてから照らす。** 一覧・辞書が来ると `in` が
    # `TypeError: unhashable type` で落ち、断りの 400 まで届かない
    target = str((request.get_json(silent=True) or {}).get("target", "all"))
    if target not in settings_presenter.TARGET_KEYS:
        return jsonify(_error("bad_target", "取り込む対象が正しくありません")), 400

    label = next(name for key, name, _ in settings_presenter.TARGETS if key == target)
    work = {
        "all": lambda c, p: data_sync.import_all(c, progress=p),
        "master": lambda c, p: data_sync.import_master(c, progress=p),
        "lot": lambda c, p: data_sync.import_lot_ledger(c, progress=p),
    }[target]
    return _start("import", label, lambda p: _with_conn(lambda c: work(c, p)))


@bp.get("/report/import-diag")
def import_diag_report():
    """取り込みの記録(`import_diag`)を別窓で見る。`?save=1` なら保存させる。

    ログフォルダは Windows では隠しフォルダ(`%LOCALAPPDATA%`)の中にあり、
    現場からは探せない。**送ってもらうための道**を画面に置く。
    `/report/` の下なので起動トークンが要る(`app/__init__.py`)。
    """
    from packaging_tool import import_diag
    path = import_diag.latest_path()
    if path is None:
        body = ("まだ取り込みの記録がありません。\n"
                "取り込みを1回実行すると作られます(起動時の自動取り込みでも作られます)。\n")
        return Response(body, mimetype="text/plain; charset=utf-8")
    try:
        body = path.read_text(encoding="utf-8", errors="replace")
    except OSError as exc:
        return Response(f"記録を読めません: {path}\n{exc}\n", status=500,
                        mimetype="text/plain; charset=utf-8")
    return Response(body, mimetype="text/plain; charset=utf-8")


def unique_path(folder, name: str):
    """`folder/name` が空いていればそのまま、あれば「名前(2).拡張子」… と番号を付ける。"""
    from pathlib import Path
    target = Path(folder) / name
    stem, suffix = target.stem, target.suffix
    n = 2
    while target.exists():
        target = Path(folder) / f"{stem}({n}){suffix}"
        n += 1
    return target


@bp.post("/api/client-store")
def client_store_write():
    """画面の覚え(`client_store`)を書く。`{"set": {キー: 値}, "delete": [キー], "only_missing": bool}`。"""
    from packaging_tool import client_store
    body = request.get_json(silent=True) or {}
    done = client_store.apply(get_db(), body.get("set") or {}, body.get("delete") or [],
                              only_missing=bool(body.get("only_missing")))
    return jsonify({"ok": True, "done": done})


@bp.post("/api/settings/import-diag/save")
def import_diag_save():
    """取り込みの記録を**書き出し先へ直接書く**(VER4.9.10。前はブラウザのダウンロードだった)。

    現場の決め:「決めたフォルダーへ直接書き、同じ名前があれば番号を付け、保存した場所を画面に出す」。
    置き場所は設定の「書き出し先」(`config.export_dir`)。
    """
    import shutil
    from packaging_tool import config, import_diag
    path = import_diag.latest_path()
    if path is None:
        return jsonify(_error("no_diag", "まだ取り込みの記録がありません。取り込みを1回実行すると作られます。")), 404
    folder = config.export_dir()
    try:
        folder.mkdir(parents=True, exist_ok=True)
        target = unique_path(folder, path.name)
        shutil.copyfile(path, target)
    except OSError as exc:
        log.warning("取り込みの記録を書けません: %s → %s: %s", path, folder, exc)
        return jsonify(_error("write_failed", f"書き出し先に書けません({folder}): {exc}")), 500
    log.info("取り込みの記録を書き出しました: %s", target)
    return jsonify({"ok": True, "path": str(target), "message": f"保存しました: {target}"})


@bp.get("/api/settings/table-bring/plan")
def table_bring_plan():
    """Access で作った表を持ってくる ── まず中を見る(書かない)。`?path=`"""
    from packaging_tool import table_bring
    # 変換ツールの場所(Access のまま読むとき)。送られてきたら覚える
    if "converter" in request.args:
        why = table_bring.set_converter_dir(request.args.get("converter", ""))
        if why:
            return jsonify(table_bring.plan_dict(table_bring.Plan(
                source=request.args.get("path", ""), message=why)))
    return jsonify(table_bring.plan_dict(
        table_bring.plan(request.args.get("path", ""))))


@bp.get("/api/settings/table-bring/progress")
def table_bring_progress():
    """「表を持ってくる」の進み具合(中を見る・持ってくる・入れ替える)。**読むだけ**。

    画面は操作のあいだ 0.5 秒ごとにここを見て、段と経過秒を出す(`table_bring.progress_snapshot`)。
    """
    from packaging_tool import table_bring
    return jsonify(table_bring.progress_snapshot())


@bp.post("/api/settings/table-bring/upload")
def table_bring_upload():
    """ドラッグ&ドロップされたファイルを受け取る。返すのは置いた場所。

    ブラウザはファイルの**場所**を教えてくれない(中身だけ渡す)。このツールは
    同じPCで動いているので、手元の作業フォルダへ置いて、そこから読む。

    画面は中身を**そのままのバイト列**で送る(名前と大きさは問い合わせに付ける)。
    デスクトップ版の窓は FormData のファイルの中身を渡さないことがあり、空のファイルが
    届いていたため(`api.postBytes`)。FormData で来たものも今までどおり受ける。
    """
    from packaging_tool import table_bring
    upload = request.files.get("file")
    if upload is not None and upload.filename:
        name, stream = upload.filename, upload.stream
    else:
        name, stream = request.args.get("name", ""), request.stream
    if not name:
        return jsonify(_error("no_file", "ファイルが届きませんでした")), 400
    size = request.args.get("size", "")
    saved, why = table_bring.save_upload(
        name, stream, expected=int(size) if size.isdigit() else None)
    if saved is None:
        return jsonify(_error("bad_file", why)), 400
    return jsonify({"path": str(saved)})


# 管理者認証が無くて断った印。**ほかの断り(権限が無い)と見分ける** ── こちらはその場で
# 認証すれば通るので、画面がパスワード欄を出す(現場の声:「パスワード求められてそれに
# 気が付かなかっただけかも。認証できていなかったら、そこで認証できるようにして」)
NEED_AUTH = "need_auth"


@bp.post("/api/settings/table-bring")
def table_bring_run():
    """選んだ表を梱包資材マスタへ足す。`{"path":…, "tables":[…]}`

    共有のマスタに書くので、マスタ管理と同じ関門(`master_admin.can_edit`
    ── 管理者パスワード、権限があれば資材モードも)を通す。
    """
    from packaging_tool import master_admin, selection_session, table_bring
    conn = get_db()
    # **パスワードは必ず。** `can_edit` はアクセス権限がまだ空のとき誰でも
    # 通す(最初の1行を入れるための逃げ道)が、表を足すのはその用途ではない
    if not selection_session.get_session(conn).admin:
        # 画面はこの印(`need_auth`)を見て、ダイアログの中にパスワード欄を出す
        return jsonify(_error(NEED_AUTH, "管理者認証が必要です。"
                              "この画面のパスワード欄で認証すると、そのまま続けます。")), 403
    allowed, why = master_admin.can_edit(conn, "")
    if not allowed:
        return jsonify(_error("not_allowed", why)), 403
    body = request.get_json(silent=True) or {}
    tables = body.get("tables")
    if not isinstance(tables, list):
        return jsonify(_error("bad_tables", "持ってくる表の指定が正しくありません")), 400
    result = table_bring.bring(str(body.get("path", "")), [str(t) for t in tables])
    payload = {"ok": result.ok, "message": result.message,
               "brought": [{"name": n, "rows": r} for n, r in result.brought],
               "backup": result.backup,
               "plan": table_bring.plan_dict(table_bring.plan_after(str(body.get("path", ""))))}
    if result.ok:
        return jsonify(payload)
    payload["error"] = {"code": result.reason, "message": result.message}
    status = {table_bring.REFUSE_EXISTS: 409,
              table_bring.REFUSE_NOTHING: 400}.get(result.reason, 422)
    return jsonify(payload), status


@bp.post("/api/settings/admin-auth")
def admin_auth():
    """管理者認証(マスタ編集・表を持ってくる・中身を入れ替える の関門)。

    以前は資材選択の口(`/api/selection/auth`)を使っていた。資材選択は
    **現場モードの権限がある端末にしか登録されない**ので、資材モードだけの
    端末(倉庫)では 404 になり、マスタを直す役目の端末がパスワードを通せ
    なかった(通しの試験で見つけた)。設定画面はどのモードにもあるので、
    ここに口を置く。状態は同じもの(`selection_session` の admin)を使う。
    """
    from packaging_tool import selection_session
    body = request.get_json(silent=True) or {}
    session = selection_session.get_session(get_db())
    result = session.authenticate(str(body.get("password", "")))
    from packaging_tool import auth_state
    payload = {"admin": {"authenticated": bool(session.admin)}, "message": result.message,
               # 画面はこれを見て、認証に関わるところをその場で描き直す
               "auth": auth_state.snapshot()}
    if result.ok:
        return jsonify(payload)
    return jsonify({**payload, "error": {"code": "denied", "message": result.message}}), 422


@bp.post("/api/settings/table-refresh")
def table_refresh_run():
    """もうある表を Access の最新にする(入れ替える・作り直す)。`{"path":…, "tables":[…]}`

    Access をまるごと変換して差し替えると、このツールが共有に足した表・列・
    行が消える。選んだ表の中身だけを入れ替える(`table_bring.refresh`)。
    関門は「表を持ってくる」と同じ(管理者パスワード + マスタを直せる権限)。
    """
    from packaging_tool import master_admin, selection_session, table_bring
    conn = get_db()
    if not selection_session.get_session(conn).admin:
        # 画面はこの印(`need_auth`)を見て、ダイアログの中にパスワード欄を出す
        return jsonify(_error(NEED_AUTH, "管理者認証が必要です。"
                              "この画面のパスワード欄で認証すると、そのまま続けます。")), 403
    allowed, why = master_admin.can_edit(conn, "")
    if not allowed:
        return jsonify(_error("not_allowed", why)), 403
    body = request.get_json(silent=True) or {}
    tables = body.get("tables")
    if not isinstance(tables, list):
        return jsonify(_error("bad_tables", "入れ替える表の指定が正しくありません")), 400
    # `empty_ok`: マスタ管理で足した列の値が空になることを確かめた(画面の確認を通った)
    result = table_bring.refresh(conn, str(body.get("path", "")), [str(t) for t in tables],
                                 empty_ok=body.get("empty_ok") is True)
    payload = {"ok": result.ok, "message": result.message,
               "refreshed": [{"name": n, "before": b, "after": a}
                             for n, b, a in result.refreshed],
               "kept_old": [{"name": n, "old": o} for n, o in result.kept_old],
               "appended": [{"name": n, "rows": r, "same": m}
                            for n, r, m in result.appended],
               "deduped": result.deduped,
               "backup": result.backup,
               "plan": table_bring.plan_dict(table_bring.plan_after(str(body.get("path", ""))))}
    if result.ok:
        return jsonify(payload)
    payload["error"] = {"code": result.reason, "message": result.message}
    status = {table_bring.REFUSE_NOTHING: 400,
              table_bring.REFUSE_NEED_CONFIRM: 409}.get(result.reason, 422)
    return jsonify(payload), status


def _dedupe_allowed() -> tuple[bool, str]:
    """`--fix` を走らせてよいか(マスタを直すのと同じ関門: 管理者認証 + 資材モードの権限)。"""
    from packaging_tool import master_admin, selection_session
    conn = get_db()
    if not selection_session.get_session(conn).admin:
        return False, "--fix(重複を消す)には管理者認証が必要です。「パスワード」の面で認証してください。"
    return master_admin.can_edit(conn, "")


@bp.post("/api/settings/dedupe")
def dedupe_run():
    """`--fix`: 共有の重複を消し(控えを取ってから)、取り込み直し、この端末の重複も消す。

    **関門はいつも通す**(管理者認証 + 資材モードの権限)。共有に重複があるかどうかを
    押す前に数えて分けると、数えたあとにほかの端末が書いた行で話が変わる。
    """
    from packaging_tool import dedupe
    allowed, why = _dedupe_allowed()
    if not allowed:
        return jsonify(_error("not_allowed", why)), 403
    path = data_sync.find_material_db()
    if path is None:
        from packaging_tool import sync_sources
        return jsonify(_error("no_source", sync_sources.material_db_missing_why())), 422
    return _start("dedupe", "--fix(重複を消す)",
                  lambda p: _with_conn(lambda c: dedupe.run_fix(c, path, progress=p)))


@bp.post("/api/settings/write-back")
def start_write_back():
    return _start("write_back", "取り込み元へ反映",
                  lambda _p: _with_conn(data_sync.write_back))


@bp.post("/api/settings/recompute")
def start_recompute():
    """パレットの適合範囲を基準表から計算し直す(VBA `RunUpdatePalletAll`)。"""
    from packaging_tool import pallet_service
    return _start("recompute", "適合範囲の再計算",
                  lambda _p: _with_conn(pallet_service.recompute_fit_ranges))


def _start(kind: str, label: str, work):
    try:
        job = jobs.get_registry().start(kind, label, work)
    except jobs.JobBusy as busy:
        # 409。同時に走らせると同じDBを2か所から書くことになる
        return jsonify({
            "error": {"code": "busy",
                      "message": f"{busy.running.label}を実行中です。"
                                 "終わってからもう一度押してください"},
            "job": settings_presenter.job_dict(busy.running),
        }), 409
    return jsonify({"job": settings_presenter.job_dict(job)}), 202


def _with_conn(func):
    """作業スレッド用に別接続を開いて処理を回す。

    `sqlite3` の接続はスレッドをまたげない(`check_same_thread=True`)。
    リクエストの接続(`get_db()`)はこのスレッドのものではないので、
    ここで開き直す ── tkinter版 `DataView._with_conn` と同じ理由。
    """
    with db.connect() as conn:
        db.apply_schema(conn)
        return func(conn)


def _error(code: str, message: str) -> dict:
    return {"error": {"code": code, "message": message}}


# ------------------------------------------------------------------
# 管理者以外停止モード(VER4.8.129。`packaging_tool/remote_stop.py`)
# ------------------------------------------------------------------
def _remote_stop_state() -> dict:
    from packaging_tool import access_control, remote_stop
    try:
        administrator = bool(access_control.is_administrator(get_db()))
    except Exception:                       # noqa: BLE001 - 判定できなければ「無い」として押させない
        administrator = False
    # 各 PC の知らせ(共有のフォルダの一覧)を読むのは Administrator の端末だけ。ほかの端末は、お願いが
    # 出ているかだけ(設定画面を開いている全 PC が数秒ごとに共有の一覧を読みに行かないように)
    view = remote_stop.overview(full=administrator).to_dict()
    view["administrator"] = administrator
    return view


# ------------------------------------------------------------------
# 作業ライン(VER4.8.144)── 実績ダッシュボードの条件表で、ロットがどのラインの作業になるか
# ------------------------------------------------------------------
@bp.get("/api/settings/work-lines")
def work_lines_state():
    """条件表(グループ・当たるライン・決まり方)。読めなければ理由。"""
    from packaging_tool import work_lines
    try:
        table = work_lines.load()
    except work_lines.Unreadable as exc:
        return jsonify({"ok": False, "why": str(exc), "groups": [], "info": {}})
    return jsonify({
        "ok": True, "path": str(table.path), "basis": table.basis, "info": table.info,
        "groups": [{"rank": g.rank, "name": g.name, "line": g.line, "vc_first": g.vc_first,
                    "use_not": g.use_not,
                    "cond": {k: v for k, v in g.cond.items()
                             if v not in (None, "") and k not in ("見る順番", "番号", "グループ名", "VC優先", "除外を使う")},
                    "not_cond": {k: v for k, v in g.not_cond.items() if v not in (None, "")} if g.use_not else {}}
                   for g in table.groups]})


@bp.post("/api/settings/work-lines/test")
def work_lines_test():
    """ロット1件がどの作業ラインになるか(なぜか)。`{"lot_no": …}`。何も書かない。"""
    from packaging_tool import work_lines
    body = request.get_json(silent=True) or {}
    return jsonify(work_lines.decide(get_db(), str(body.get("lot_no") or "")).to_dict())


# ------------------------------------------------------------------
# 日報から予定ロットを作業済みにする(VER4.9.8。`nippou_done`)
# ------------------------------------------------------------------
@bp.get("/api/settings/nippou-done")
def nippou_done_state():
    from packaging_tool import nippou_done
    return jsonify(nippou_done.last_outcome().to_dict())


@bp.post("/api/settings/nippou-done")
def nippou_done_run():
    """いま見る(この端末のラインの予定ロットを日報と突き合わせる)。結果を返す。"""
    from packaging_tool import access_control, data_sync, nippou_done
    from packaging_tool.line_names import OFFICIAL
    from packaging_tool.warehouse_service import this_terminal
    conn = get_db()
    state = access_control.line_state(conn, access_control.current_identity())
    lines = list(OFFICIAL) if state.leader else list(state.lines)
    got = nippou_done.check(conn, lines=lines, terminal=this_terminal())
    nippou_done.remember(got)
    if got.done:
        data_sync.write_back_in_background()
    return jsonify(got.to_dict())


# ------------------------------------------------------------------
# 保守: テストロット(VER4.9.6)── 特殊モードの発火を確かめる、この PC だけのロット(`test_lots`)
# ------------------------------------------------------------------
def _test_lots_state(conn, **extra):
    from packaging_tool import test_lots
    return jsonify({
        "presets": [{"key": p.key, "label": p.label, "expect": p.expect,
                     "expect_label": test_lots.EXPECT_LABEL.get(p.expect, p.expect), "note": p.note,
                     "values": test_lots.values_of(p.key)} for p in test_lots.PRESETS],
        "fields": [{"key": k, "label": label, "number": k in test_lots.NUMBER_FIELDS}
                   for k, label in test_lots.FIELDS],
        "lots": test_lots.list_lots(conn),
        "field_mode": current_mode() == modes.FIELD,
        **extra})


def _test_lot_refuse(exc):
    return jsonify({"error": {"code": "test_lot", "message": str(exc)}}), 400


@bp.get("/api/settings/test-lots")
def test_lots_state():
    return _test_lots_state(get_db())


@bp.post("/api/settings/test-lots")
def test_lots_create():
    """`{"preset": key, "values": {...}}`。手元の仕掛の表へ入れる(共有には書かない)。"""
    from packaging_tool import test_lots
    body = request.get_json(silent=True) or {}
    conn = get_db()
    try:
        made = test_lots.create(conn, str(body.get("preset") or ""), body.get("values") or {})
    except test_lots.TestLotError as exc:
        return _test_lot_refuse(exc)
    return _test_lots_state(conn, message=f"テストロット {made['lot_no']}({made['name']})を作りました", made=made)


@bp.post("/api/settings/test-lots/<lot_no>/delete")
def test_lots_delete(lot_no: str):
    from packaging_tool import test_lots
    conn = get_db()
    try:
        test_lots.delete(conn, lot_no)
    except test_lots.TestLotError as exc:
        return _test_lot_refuse(exc)
    return _test_lots_state(conn, message=f"テストロット {lot_no.upper()} を消しました")


def _check_one(conn, lot_no: str) -> dict:
    """ロットを開いて資材展開し、資材選択の帯(特殊モード)を読む。ロット検索から開くのと同じ道を通る。"""
    from packaging_tool import selection_session, test_lots, work_context
    from packaging_tool.presenters import selection as sel_presenter

    from . import lot as lot_routes
    detail = lot_routes._select(conn, lot_no)
    if not detail.get("found"):
        return {"lot_no": lot_no, "found": False, "why": "ロットが見つかりません"}
    context = work_context.get_context()
    context.expand_materials()
    session = selection_session.get_session(conn)
    if session.presenter.mode_1p0113:
        session.reload_1p0113_materials()
    view = sel_presenter.build_view(session, available=True)
    kind = view.banner.kind if view.banner.visible else ""
    return {"lot_no": lot_no, "found": True, "spec": detail.get("packaging_spec", ""),
            "badges": [b.get("text", "") for b in detail.get("odr_badges", [])],
            "kind": kind, "kind_label": test_lots.EXPECT_LABEL.get(kind, kind), "banner": view.banner.text}


@bp.post("/api/settings/test-lots/check")
def test_lots_check():
    """テストロットを順に開いて、期待した特殊モードになるかを並べる。`{"lot_no": …}` なら1件。

    作業中のロットは替わるので、終わったら元のロットに戻す(元が無ければ最後のテストロットのまま)。
    """
    from packaging_tool import test_lots, work_context
    if current_mode() != modes.FIELD:
        return jsonify({"error": {"code": "wrong_mode",
                                  "message": "特殊モードの確かめは現場モードで行います(資材選択が現場モードの画面のため)。"}}), 403
    body = request.get_json(silent=True) or {}
    conn = get_db()
    lots = test_lots.list_lots(conn)
    only = str(body.get("lot_no") or "").strip().upper()
    if only:
        lots = [lot for lot in lots if lot["lot_no"] == only]
    before = work_context.get_context().lot_no
    results = []
    for lot in lots:
        got = _check_one(conn, lot["lot_no"])
        got.update(name=lot["name"], expect=lot["expect"], expect_label=lot["expect_label"],
                   ok=got.get("found") and got.get("kind") == lot["expect"])
        results.append(got)
    if before and not test_lots.is_test_lot(before) and not only:
        from . import lot as lot_routes
        lot_routes._select(conn, before)
    passed = sum(1 for r in results if r["ok"])
    return _test_lots_state(conn, results=results,
                            message=f"確かめました: {passed} / {len(results)} 件 期待どおり")


@bp.post("/api/settings/test-lots/<lot_no>/open")
def test_lots_open(lot_no: str):
    """そのテストロットを作業中のロットにして資材展開し、資材選択へ移る(画面で確かめる)。"""
    if current_mode() != modes.FIELD:
        return jsonify({"error": {"code": "wrong_mode", "message": "資材選択は現場モードの画面です。"}}), 403
    conn = get_db()
    got = _check_one(conn, lot_no.upper())
    if not got.get("found"):
        return jsonify({"error": {"code": "not_found", "message": got.get("why", "")}}), 404
    return jsonify({"ok": True, "next": "/selection", "message": f"Lot {lot_no.upper()} を開きました({got['kind_label']})"})


@bp.get("/api/settings/remote-stop")
def remote_stop_state():
    """いまのお願いと、各 PC の様子(管理者の画面が数秒ごとに見る)。"""
    return jsonify(_remote_stop_state())


@bp.post("/api/settings/remote-stop/start")
def remote_stop_start():
    """お願いを出す。`{"password": …, "reason": …}`。管理者パスワード **かつ** この端末に Administrator。"""
    from packaging_tool import remote_stop
    body = request.get_json(silent=True) or {}
    result = remote_stop.issue(str(body.get("password", "")), get_db(), str(body.get("reason", "")))
    return _remote_stop_reply(result)


@bp.post("/api/settings/remote-stop/clear")
def remote_stop_clear():
    """解除する(更新が終わった)。`{"password": …}`。"""
    from packaging_tool import remote_stop
    body = request.get_json(silent=True) or {}
    result = remote_stop.clear(str(body.get("password", "")), get_db())
    return _remote_stop_reply(result)


def _remote_stop_reply(result):
    from packaging_tool import remote_stop
    payload = {"message": result.message, "state": _remote_stop_state()}
    if result.ok:
        return jsonify(payload)
    status = {remote_stop.REFUSE_PASSWORD: 403, remote_stop.REFUSE_NOT_ADMIN: 403,
              remote_stop.REFUSE_ALREADY: 409, remote_stop.REFUSE_NOT_ACTIVE: 409}.get(result.reason, 422)
    return jsonify({**payload, **_error(result.reason, result.message)}), status
