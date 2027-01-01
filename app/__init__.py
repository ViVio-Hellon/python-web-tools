"""Flask アプリの組み立て

社内「汎用Webアプリ作成 基盤仕様書」に沿った構成。
起動・停止・監視の詳細は docs/設計.md の §2。

【モードと権限】
モードは **現場** と **資材** の2つ(`packaging_tool/modes.py`)。
発注の「確認済みにする」「取り消し」は資材課だけの操作で、二重に守る。

1. **権限が無い端末には登録しない。** `アクセス権限` マスタが
   `mode:material` を与えていなければ、資材専用のエンドポイントは
   **この プロセスに存在しない**(404)。隠すのではなく、無い
2. **権限があっても、いま資材モードで見ていなければ断る。** 登録された
   うえで要求ごとに現在のモードを確かめ、現場モードなら 403

以前は「どのポートで起動したか」だけで分けていた。守っていたのは
**誰か**ではなく**どのショートカットを押したか**で、同じPCの別の人が
資材のポートを開けば資材の操作ができてしまう。1 が身元による分離、
2 が誤操作の防止で、役割が違うので両方置いている。
"""
from __future__ import annotations

import secrets
import threading
import time
from pathlib import Path
from typing import Optional
from urllib.parse import unquote

from flask import Flask, g, jsonify, request

from packaging_tool import (access_control, app_config, config, db, idle_exit,
                            logging_utils, modes, screen_lock, trace_log)
from packaging_tool.logging_utils import get_logger

# **起動時の権限で登録するかどうかが決まるモード。**
#
# ここに挙げたモードだけが「あとから権限を足しても開き直すまで効かない」。
# 資材モードの操作は要求のたびに権限を見る形に直してあるので
# (`warehouse.material_only` の `before_request`)、**開き直しは要らない**。
# 設定画面の案内もこの表を見る ── 2か所で持つと、直したのに案内だけが
# 残って「面倒ですよ」と言われる(実際に言われた)
#
# VER4.8.108 で現場の画面も起動時の権限によらず登録し、要求のたびに断る形にしたので(`_guard_field_screens`)、
# 開き直しが要るモードは無くなった(マスタ反映もれ #15)
GATED_MODES: tuple[str, ...] = ()

# 現場モードの画面(ブループリント名)。現場モードの権限が無ければ、要求のたびに 404 で断る
FIELD_SCREEN_BLUEPRINTS = frozenset({"log", "selection", "layout"})

log = get_logger("app")

APP_DIR = Path(__file__).resolve().parent

# 起動トークンと同一オリジン確認を要求する経路。
#
# **業務データを返す経路はここに入れる。** `/api/*` だけを見ていたころ、
# Phase 6d で足した `/report/label` `/report/cut-request` が素通しになって
# いました(帳票にはLot番号・品名・板厚・寸法・梱包数が丸ごと入ります)。
# 画面側は `?t=` を付けて開いていたので、書いた側は守られているつもりで、
# テストもトークン付きで叩いていたため気づけませんでした。
#
# 画面のHTML(`/selection` 等)を入れないのは、ブラウザのアドレス欄から
# 開く経路だからです。中身は空の器で、業務データは `/api/*` から取ります。
TOKEN_REQUIRED_PREFIXES = ("/api/", "/report/")

# `/api/*` のうち、起動トークンを要求しないもの。
#
# `/api/health` を素通しにするのは、**まだトークンを知らない相手**が
# 正当に問い合わせる場面があるため:
#   - 多重起動の判定(基盤仕様書 2.4)。後から起動したプロセスは、
#     そのポートに居るのが自分と同じアプリかどうかを知る必要がある
#   - 起動待機画面が、アプリの準備が終わったかを確かめる(同 2.3)
# 返すのは識別情報と状態だけで、業務データは一切含めない。
#
# `/api/alive`(心拍)も素通しにします。返すのは「受け取った」だけで
# 業務データを含みません。トークンを要求すると、**トークンが切れた
# 画面が黙って死んだ扱いになり**、開いているのに終了してしまいます。
TOKEN_EXEMPT_PATHS = frozenset({"/api/health", "/api/alive"})

# 「いま使っているタブ」の確認をしない経路(`packaging_tool/screen_lock.py`)。
#
# `/api/health` は**譲ったことを古いタブへ伝える口**なので、ここで
# 断ってしまうと伝わらない(応答の `screen_ok` がその知らせ)。
# `/api/alive` も同じ理由 ── 心拍を断ると、開いているタブが死んだ扱いに
# なって自動終了が誤る。どちらも業務データを含まない。
SCREEN_EXEMPT_PATHS = frozenset({"/api/health", "/api/alive", "/api/client-error", "/api/busy"})

# 操作の足跡(1要求1行)に**書かない**もの。数秒〜1分おきに来る見張り・
# 進捗の問い合わせで、書くと肝心の操作が押し流される。
# 前方一致で見る。`only_if_changed=1` の見張り(倉庫)も同じ扱い
QUIET_PREFIXES = ("/static/", "/api/alive", "/api/health", "/api/busy", "/api/jobs",
                  "/api/client-error")
QUIET_GET_PREFIXES = ("/api/log",)

# 設定の「ログ」の面にも残す断り(VER4.8.118)。権限が無い・モードが違う(403・404)、混んでいる(503)
KEEP_REFUSAL_STATUS = frozenset({403, 404, 503})
# これより長くかかった操作は、設定の「ログ」の面にも残す(ミリ秒)
SLOW_KEEP_MS = 30_000


def create_app(mode: str = modes.FIELD, *,
               token: Optional[str] = None,
               port: Optional[int] = None,
               grant: Optional[access_control.Grant] = None) -> Flask:
    """アプリを1つ組み立てる。

    `mode` は起動時のモード。旧名(`warehouse`)も受ける。
    `token` を省略すると起動ごとに新しく作る。テストからは固定値を渡せる。

    `grant` を渡すと権限の引き直しをしない。本番は省略して
    `アクセス権限` マスタから引く ── 渡せるようにしてあるのは、
    権限ごとに何が登録されるかを試験が確かめられるようにするため。

    **権限が無いモードでは起動しない。** 資材モードで起動しようとして
    権限が無ければ、現場モードへ落として理由を残す ── 起動そのものを
    失敗させると、権限を直す画面(設定)にも辿り着けなくなる。
    """
    requested = modes.normalize(mode)
    if requested not in modes.KEYS:
        raise ValueError(
            f"未知のモード: {mode!r} (使えるのは {', '.join(modes.KEYS)})")

    given_grant = grant
    grant = grant if grant is not None else startup_grant()
    mode_note = ""
    if not grant.allows_mode(requested):
        mode_note = (f"{modes.label(requested)}モードの権限が無いため、"
                     f"{modes.label(modes.DEFAULT)}モードで開いています")
        log.warning("%s (%s)", mode_note, grant.identity.label())
        requested = modes.DEFAULT

    app = Flask(__name__,
                template_folder=str(APP_DIR / "templates"),
                static_folder=str(APP_DIR / "static"))

    app.config.update(
        MODE=requested,
        # `MODE_NOTE` が言っているモード。**このモードの権限が戻ったら一言は出さない**(`shell`。VER4.8.108〜。
        # 以前は起動し直すまで「…の権限が無いため…で開いています」が残っていた)
        NOTE_MODE=modes.normalize(mode) if mode_note else "",
        # 起動時に引いた権限。マスタを取り込み直すと変わるので、
        # 画面を出すたびに引き直す(`current_grant()`)。ここに持つのは
        # **エンドポイントを登録するかどうか**を決めた時点の写し
        STARTUP_GRANT=grant,
        # 呼び手が権限を明示した場合だけ入る。入っていれば毎回の
        # 引き直しもこれを使う(試験が権限ごとの振る舞いを固定できる)
        GIVEN_GRANT=given_grant,
        MODE_NOTE=mode_note,
        # 起動ごとの合言葉。同じPC上の別プロセスや、利用者が偶然開いた
        # 外部のWebページから叩かれないようにする
        TOKEN=token or secrets.token_urlsafe(32),
        PORT=port or app_config.port(requested),
        APP_ID=app_config.app_id(),
        VERSION=app_config.version(),
        DISPLAY_NAME=app_config.display_name(),
        STARTED_AT=time.time(),
        # 起動直後は準備中。重い初期化(スキーマ適用・自動取り込み)が
        # 終わってから True にする。起動待機画面はこれを見て切り替える
        READY=False,
        STAGE="アプリを準備中",
        STAGE_KEY="prepare",
        STARTUP_ERROR="",
        # セッションクッキーは使わないが、Flask の secret_key は
        # flash などが暗黙に要求することがあるので入れておく
        SECRET_KEY=secrets.token_hex(16),
    )

    # **ログの出力先を決めてから**動き出す(設定画面で指定があればそこへ)
    trace_log.apply_log_dir()
    trace_log.prune()
    _register_trace(app)
    _register_security(app)
    _register_db(app)
    _register_mode_follow(app)
    _register_rust_gate(app)
    _register_static_version(app)
    _register_routes(app)

    log.info("create_app: mode=%s port=%s 権限=%s (%s)",
             requested, app.config["PORT"], sorted(grant.codes),
             grant.identity.label())
    # 後から追うときの前提。**どの版・どの置き場所で動いていたか**
    log.info("起動: 版 %s / 手元のDB %s / マスタ %s / ログ %s",
             app.config["VERSION"], config.DB_PATH, config.master_db_dir(),
             config.log_dir())
    return app


# ------------------------------------------------------------------
# 権限
# ------------------------------------------------------------------
def startup_grant() -> access_control.Grant:
    """起動時にこの端末の権限を引く。

    **中身は `access_control` にある。** 起動の入口(`start_app`)が
    Flask を読まずに呼べるようにするためで、ここは今までどおりの
    名前で呼べるようにしているだけ(呼び出し側を書き換えない)。
    """
    return access_control.startup_grant()


def current_grant() -> access_control.Grant:
    """いまの権限。**画面を出すたびに引き直す。**

    マスタを取り込み直せばその場で効く。起動時の写しだけを見ていると、
    権限を直したのにアプリを開き直すまで反映されない。

    ただし**登録済みのエンドポイントは増えない**。起動時に権限が無くて
    登録しなかったものは、権限を足しても開き直すまで 404 のまま
    (設定画面がそう案内する)。
    """
    from flask import current_app

    if "grant" not in g:
        given = current_app.config.get("GIVEN_GRANT")
        # **足りなければ取り込み元を見に行く。** 権限を足したのに
        # 切り替えられない、の出どころがここだった ── 直す仕組み
        # (`resync`)が、出ていないボタンの向こうにあった
        # (`access_control.resolve_for_screen` の説明)
        g.grant = (given if given is not None
                   else access_control.resolve_for_screen(get_db()))
    return g.grant


def current_mode() -> str:
    from flask import current_app
    return current_app.config["MODE"]


# モードを切り替えるとき、断る前のアクセス権限の読み直しを待つ上限(秒。VER4.8.115)。
# 押した操作なので画面の見張りより少し長く待つ。間に合わなければ手元の権限で決める
from packaging_tool.bounded import wait_seconds as _wait_seconds  # noqa: E402
MODE_RESYNC_WAIT_SEC = _wait_seconds(5.0)


def set_mode(mode: str) -> bool:
    """モードを切り替える。権限が無ければ False。

    プロセスに1つの状態。このアプリは**1台のPCを1人が使う**前提なので、
    作業状態(`work_context`)と同じ持ち方にそろえている。

    **断る前に、アクセス権限だけ取り込み元から読み直す。**
    マスタ管理から書けばその場で手元へ追いつくが、それ以外の経路
    (Access側の変換を別途やり直す・別の端末が同時に書く等)では
    手元が取り込み元より遅れて残ることがある。「マスタには正しい行が
    入っているのに切り替わらない」という声は、たいていこれが原因
    (`access_control.resync` の説明を参照)。読み直しても通らないなら、
    行が本当に足りていないということなので、そこで素直に断る。
    """
    from flask import current_app
    key = modes.normalize(mode)
    if key not in modes.KEYS:
        return False
    if not current_grant().allows_mode(key):
        if access_control.resync_bounded(get_db(), MODE_RESYNC_WAIT_SEC):
            g.pop("grant", None)              # 読み直した内容で引き直す
        if not current_grant().allows_mode(key):
            return False
    current_app.config["MODE"] = key
    log.info("モードを切り替えました: %s", key)
    if key != modes.FIELD:
        # 簡易在庫の配置編集は現場モードだけ。編集をONにしたまま資材へ
        # 移ると、資材の画面で箱が掴めてしまう。**保存していない変更は
        # 残す**(現場へ戻れば保存できる。捨てると黙って消える)
        from packaging_tool import pallet_map_session
        pallet_map_session.stop_editing()
    return True


def grant_allows(mode: str) -> bool:
    """いまの権限でそのモードが使えるか。**断る前に一度だけ**取り込み元からアクセス権限を読み直す
    (手元が遅れているだけのことがある。`warehouse.material_only` と同じ考え方)。"""
    from flask import current_app
    if current_grant().allows_mode(mode):
        return True
    if current_app.config.get("GIVEN_GRANT") is None and access_control.resync_bounded(get_db()):
        g.pop("grant", None)                  # 読み直した内容で引き直す
        return current_grant().allows_mode(mode)
    return False


def follow_grant() -> Optional[str]:
    """**いま開いているモードの権限が外れたら、その場で使えるモードへ切り替える**(マスタ反映もれ #14)。

    以前は、アクセス権限からいまのモードを消しても、モードを切り替えるか起動し直すまで
    そのモードのまま使えた(資材モードの発注一覧・受け入れ、現場モードの払い出しなど)。
    切り替えたら新しいモードを返す(変わらなければ None)。使えるモードが1つも無ければ動かさない。
    """
    from flask import current_app
    mode = current_app.config["MODE"]
    try:
        if grant_allows(mode):
            return None
        grant = current_grant()
    except Exception:                         # noqa: BLE001 - 権限を引けなければ動かさない
        log.debug("権限を引けませんでした(次の要求で試します)", exc_info=True)
        return None
    if not grant.allowed_modes():
        return None
    new = grant.startup_mode()
    current_app.config.update(
        MODE=new, NOTE_MODE=mode,
        MODE_NOTE=f"{modes.label(mode)}モードの権限が外れたため、{modes.label(new)}モードに切り替えました")
    log.warning("%sモードの権限が外れたため、%sモードに切り替えました (%s)",
                modes.label(mode), modes.label(new), grant.identity.label())
    if new != modes.FIELD:
        # `set_mode` と同じ。保存していない図の変更は残す
        from packaging_tool import pallet_map_session
        pallet_map_session.stop_editing()
    return new


def _register_mode_follow(app: Flask) -> None:
    @app.before_request
    def _follow_grant():                        # noqa: ANN202 - Flaskのフック
        """要求のたびに、いまのモードの権限がまだあるかを見る(外れていれば切り替える)。

        準備中・静的ファイル・心拍の生存連絡には触らない。`/api/health` は画面からの
        問い合わせ(番号付き)だけ ── 起動の判定は権限を要らないので DB を開かせない。
        """
        if not app.config.get("READY"):
            return None
        path = request.path
        if path.startswith("/static/") or path == "/api/alive":
            return None
        if path == "/api/health" and not request.headers.get(screen_lock.HEADER):
            return None
        follow_grant()
        return None

    @app.before_request
    def _guard_field_screens():                 # noqa: ANN202 - Flaskのフック
        """**現場の画面は起動時の権限によらず登録し、要求のたびに断る**(マスタ反映もれ #15)。

        以前は起動時の権限で登録するかを決めていたので、資材モードだけで起動した端末に
        現場モードを足すと、切替は出るのに資材選択などの画面が 404 のままだった(開き直すまで)。
        権限が無いときは今までどおり 404(画面そのものが無い扱い)。
        """
        if request.blueprint not in FIELD_SCREEN_BLUEPRINTS:
            return None
        try:
            allowed = grant_allows(modes.FIELD)
        except Exception:                       # noqa: BLE001 - 引けなければ起動時の権限で決める
            allowed = app.config["STARTUP_GRANT"].allows_mode(modes.FIELD)
        if allowed:
            return None
        log.info("現場モードの権限が無いため断りました: %s", request.path)
        from flask import abort
        abort(404)


# ------------------------------------------------------------------
# セキュリティ (設計書 §3.6)
# ------------------------------------------------------------------
# ほかのサイトから読み込まれた画面を断るときの文。**画面そのもの(HTML)で返す**
# ── 利用者の目に入るのは新しいタブか、何も見えない埋め込みのどちらか
FOREIGN_PAGE_HTML = """<!doctype html><meta charset="utf-8">
<title>梱包資材総合ツール</title>
<body style="font-family:sans-serif;padding:2em;line-height:1.8">
<h1 style="font-size:1.2em">この画面は、ほかのページから開かれたため表示しませんでした</h1>
<p>いま使っている画面を守るためです(ほかのページがこのツールを読み込むと、
使っている画面の操作ができなくなっていました)。</p>
<p>ツールはデスクトップのショートカット(Start.vbs)か、ツールの画面から開いてください。</p>
</body>"""


def _refuse_foreign_page():
    """**ほかのサイトのページ**が、このツールの画面を読み込んだら断る。

    画面(HTML)はアドレス欄から開けるようにトークン無しで返している。
    中身は読まれない(ブラウザが別のサイトには見せない)が、**読み込まれた
    だけで「新しいタブが開いた」扱いになり、利用者の画面が「このタブは、
    あとから開いたタブに操作を譲りました」で止まっていた**。
    ほかのサイトのタブが `<img>`・`<iframe>`・リンク・`window.open` で
    このアドレスを読むだけで起きる(試験で確かめた)。

    ブラウザは読み込みのたびに、どこから来たか(`Sec-Fetch-Site`)を付ける:
        none         … アドレス欄・ショートカット・ブックマーク → 通す
        same-origin  … このツールの画面から → 通す
        same-site    … 同じPCの別のポート(ほかのローカルの道具など) → 断る
        cross-site   … ほかのサイト → 断る
    付いていない(古いブラウザ・curl・試験)ときは通す。
    断るときは**画面を開いた扱いにしない**(使っているタブを取り上げない)。
    """
    if request.method != "GET" or request.path.startswith("/static/"):
        return None
    site = request.headers.get("Sec-Fetch-Site", "")
    if site not in ("cross-site", "same-site"):
        return None
    log.warning("ほかのページからの画面の読み込みを断りました: %s (%s)",
                request.path, site)
    return FOREIGN_PAGE_HTML, 403, {"Content-Type": "text/html; charset=utf-8"}


def _register_trace(app: Flask) -> None:
    """**後から追えるように**、要求ごとに操作番号を振って足跡を残す。

    - 要求1つに操作番号。その要求の間に出た行の頭に `[番号]` が付く
    - 終わったら1行: 何を(方法・経路)・入力(パスワードは伏せる)・
      結果(状態番号)・かかった時間。**断ったときは理由も**
      (「押したのに何も起きない」の大半は、断りの理由で説明がつく)
    - 思わぬ例外は**エラー番号**付きで、トレースバックごとエラー記録へ。
      画面にも同じ番号を出す ── 現場から番号を聞けば、その1件に
      たどり着ける(`logging_utils` の説明)
    """
    def _quiet() -> bool:
        path = request.path
        if path.startswith(QUIET_PREFIXES):
            return True
        if request.method == "GET" and path.startswith(QUIET_GET_PREFIXES):
            return True
        return request.args.get("only_if_changed") == "1"

    @app.before_request
    def _begin_operation():                     # noqa: ANN202 - Flaskのフック
        if request.path.startswith("/static/"):
            return
        info = {"id": logging_utils.new_operation_id(),
                "method": request.method, "path": request.path,
                "page": unquote(request.headers.get("X-Tool-Page", ""))[:300]}
        if request.query_string:
            info["query"] = request.query_string.decode("utf-8", "replace")[:300]
        if request.method == "POST" and request.is_json:
            info["input"] = trace_log.describe_input(request.get_json(silent=True))
        g.trace_started = time.perf_counter()
        g.trace_token = logging_utils.begin_operation(info)
        # 返らなければ、どこで止まっているかをログに残す(VER4.8.115。`stall_watch`)
        from packaging_tool import stall_watch
        stall_watch.begin(f"{request.method} {request.path}")

    @app.after_request
    def _footprint(response):                   # noqa: ANN202 - Flaskのフック
        op = logging_utils.current_operation()
        if op is None or _quiet():
            return response
        took = (time.perf_counter() - g.get("trace_started", time.perf_counter())) * 1000
        what = f"{request.method} {request.full_path.rstrip('?')}"
        tail = f" 入力 {op['input']}" if op.get("input") else ""
        if response.status_code >= 400 and response.is_json:
            body = response.get_json(silent=True) or {}
            info = body.get("error") if isinstance(body.get("error"), dict) else {}
            why = info.get("message") or body.get("message") or ""
            # 権限・モード・混んでいる で断ったものは、設定の「ログ」の面にも残す(VER4.8.118)。
            # 入力の誤りなど業務の断り(400・422)は、その日のログファイルだけ
            keep = response.status_code in KEEP_REFUSAL_STATUS
            log.warning("断り %s → %s %s「%s」(%dms)%s", what, response.status_code,
                        info.get("code", ""), why, took, tail,
                        extra={"keep": True, "kind": "断った操作"} if keep else None)
        elif g.get("rust_gate"):
            log.info("操作 %s → 確かめを通しました(Rust が答えます)(%dms)%s", what, took, tail)
        else:
            log.info("操作 %s → %s (%dms)%s", what, response.status_code, took, tail)
        if took >= SLOW_KEEP_MS:
            # **時間のかかった操作も残す**(VER4.8.118。現場の声「検索一つに15分とかかかる事がある。
            # その時そのタイミングに立ち会えないのでログを見るしかないが出ていない」)。
            # 開くと、同じ操作番号の行(何を読んで何を待ったか)がそのまま付いてくる
            log.warning("時間のかかった操作: %s → %s(%.0f秒)%s", what, response.status_code,
                        took / 1000, tail, extra={"keep": True, "kind": "時間のかかった操作"})
        return response

    @app.teardown_request
    def _end_operation(_exc):                   # noqa: ANN202 - Flaskのフック
        from packaging_tool import stall_watch
        stall_watch.end()
        token = g.pop("trace_token", None)
        if token is not None:
            try:
                logging_utils.end_operation(token)
            except ValueError:                  # 別の文脈で終わった(試験など)
                pass

    @app.errorhandler(Exception)
    def _unexpected(exc):                       # noqa: ANN202 - Flaskのフック
        from werkzeug.exceptions import HTTPException
        if isinstance(exc, HTTPException):
            return exc                          # 404 などは今までどおり
        ref = logging_utils.new_error_ref()
        log.error("思わぬエラー: %s %s: %s", request.method, request.path, exc,
                  exc_info=exc, extra={"ref": ref})
        message = (f"思わぬエラーが起きました(エラー番号 {ref})。"
                   "もう一度試しても同じなら、この番号を担当に伝えてください"
                   "(設定 →「ログ」で中身を見られます)。")
        if request.path.startswith("/api/"):
            body = _error("internal", message)
            body["error"]["ref"] = ref
            return jsonify(body), 500
        return (f"<!doctype html><meta charset=\"utf-8\"><title>エラー</title>"
                f"<body style=\"font-family:sans-serif;padding:2em\"><p>{message}</p>",
                500, {"Content-Type": "text/html; charset=utf-8"})


RUST_GATE_HEADER = "X-Rust-Gate"


def _rust_context() -> str:
    """Rust が答えるのに要る、Python が持っているもの(いまのモード・端末・下書き)。JSON の1行。"""
    path = request.path
    if not (path.startswith("/api/warehouse/") or path.startswith("/api/cut-requests")
            or path.startswith("/report/cut-sent/")):
        return ""
    import json

    from packaging_tool import warehouse_service
    got = {"material": current_mode() == modes.MATERIAL, "terminal": warehouse_service.this_terminal()}
    if path == "/api/warehouse/orders":
        from .routes import rust_side
        got.update(rust_side._field_state())
    if path == "/api/warehouse/export":
        got["export_dir"] = str(config.order_csv_dir())
    return json.dumps(got)


def _register_rust_gate(app: Flask) -> None:
    """Rust へ移した道の「確かめだけ」(docs/Rust移行台帳.md)。

    Rust が答える要求も、先に**ここまでの確かめ**(合言葉・譲ったタブ・現場の画面の権限・モードの追従・
    操作の記録)を Python で通す ── 確かめの持ち主を Python と Rust の2つにしないため。外枠が
    `X-Rust-Gate: 1` を付けて同じ要求を送り、ここまで通れば 204 を返す(画面の処理はしない)。
    断られたら、その答えを外枠がそのまま画面へ返す。外から来た `X-Rust-Gate` は外枠が消してから渡す。
    **ほかの `before_request` より後に登録する**(ここより前の確かめが全部済んでから)。
    """
    @app.before_request
    def _rust_gate():                           # noqa: ANN202 - Flaskのフック
        if request.headers.get(RUST_GATE_HEADER) != "1":
            return None
        # その画面だけの確かめ(モード・権限。ブループリントの `before_request`)も通す
        for check in (app.before_request_funcs.get(request.blueprint, ()) if request.blueprint else ()):
            refused = check()
            if refused is not None:
                return refused
        g.rust_gate = True
        return "", 204, {"X-Rust-Context": _rust_context()}


def _register_security(app: Flask) -> None:
    @app.before_request
    def _check_request():                       # noqa: ANN202 - Flaskのフック
        # --- Host 検証 (DNSリバインディング対策) ---
        # 攻撃者のドメインを 127.0.0.1 に向けられても、Hostヘッダが
        # 一致しないので弾ける
        host = (request.host or "").split(":")[0]
        allowed = ("127.0.0.1", "localhost")
        if app.config.get("BRIDGE"):
            # デスクトップ版: 外枠(Tauri)の窓の宛先。TCP を通らないので
            # リバインディングの心配は無いが、知らない宛先は今までどおり断る
            allowed = allowed + app_config.BRIDGE_HOSTS
        if host not in allowed:
            log.warning("Host不一致で拒否: %s", request.host)
            return jsonify(_error("bad_host", "このアドレスからは利用できません")), 400

        if not any(request.path.startswith(p) for p in TOKEN_REQUIRED_PREFIXES):
            return _refuse_foreign_page()

        # --- 同一オリジンの確認 ---
        # ブラウザが付ける Fetch Metadata。付いていない場合(古い
        # クライアント・curl)は素通しし、トークンで守る
        fetch_site = request.headers.get("Sec-Fetch-Site")
        if fetch_site and fetch_site not in ("same-origin", "none"):
            log.warning("別オリジンからの要求を拒否: %s %s", fetch_site, request.path)
            return jsonify(_error("cross_origin", "別のページからは利用できません")), 403

        # --- 起動トークン ---
        if request.path in TOKEN_EXEMPT_PATHS:
            return None
        supplied = (request.headers.get("X-Tool-Token")
                    or request.args.get("t", ""))
        # バイト列で比べる。`compare_digest` に str を渡すと非ASCIIで
        # TypeError になり、**500 を返してしまう**(送られた値は誰にでも
        # 決められるので、素直に 401 を返さなければならない)
        if not secrets.compare_digest(supplied.encode("utf-8"),
                                      app.config["TOKEN"].encode("utf-8")):
            log.warning("トークン不一致で拒否: %s", request.path)
            return jsonify(_error(
                "bad_token",
                "この画面は無効になりました。アプリを開き直してください")), 401

        # --- いま使っているタブか (`packaging_tool/screen_lock.py`) ---
        # 同じアドレスを2枚開くと、**どちらも同じ作業状態を触る**。
        # 操作できるのは最後に開いた1枚だけにする。
        #
        # **番号を送ってこない相手は素通しする。** `curl`・試験、そして
        # ヘッダを付けられない読み込み(`<img>`/`<iframe>` で開く帳票)が
        # ここに入る ── 守りたいのはタブどうしの取り合いで、それらを
        # 巻き込む理由は無い。
        if request.path in SCREEN_EXEMPT_PATHS:
            return None
        if not screen_lock.is_active(request.headers.get(screen_lock.HEADER, "")):
            log.warning("譲ったタブからの要求を拒否: %s", request.path)
            return jsonify(_error(screen_lock.REFUSE_TAKEN,
                                  screen_lock.REFUSE_MESSAGE)), 409
        return None

    @app.after_request
    def _headers(response):                     # noqa: ANN202 - Flaskのフック
        # CORS ヘッダは**一切返さない**(返さないことが対策)
        response.headers["X-Content-Type-Options"] = "nosniff"
        response.headers["X-Frame-Options"] = "SAMEORIGIN"
        response.headers["Referrer-Policy"] = "no-referrer"
        _apply_cache_policy(response)
        return response


# 静的ファイルを控えておいてよい期間(秒)。URLに版が入っているので、
# 入れ替えれば URL が変わり、**必ず取り直される**
STATIC_MAX_AGE = 7 * 24 * 60 * 60


def _apply_cache_policy(response) -> None:
    """何を控えてよくて、何を控えてはいけないか。

    【なぜここを明示するのか】
    **「アプリを入れ替えたのに古いまま」の正体がここでした。**
    以前は `/api/` にだけ `no-store` を付けていて、**画面のHTMLには
    キャッシュの指示が1つもありませんでした**。指示が無いHTMLは、
    ブラウザが自分の判断で控えます(発見的キャッシュ・戻る操作・
    `nav.js` の取得)。版のバッジはそのHTMLの中にあるので、
    入れ替えても古い版が出続けます。

    分け方は1行で言えます:

    - **版がURLに入っているもの(静的ファイル)は、長く控えてよい。**
      入れ替えればURLが変わるので、古いものが出ることはない
    - **それ以外は控えない。** 画面のHTMLも、APIの応答も、
      いま作ったものを毎回渡す

    【版が入るのは入口だけ、という落とし穴】
    版を付けるのは `url_for('static', ...)`(`_register_static_version`)で、
    それが効くのは**テンプレートが名指しするファイルだけ**です。
    その中の

        import * as mapedit from "../mapedit.js";

    は版の付かない素のURLで取りに行きます。ここに `immutable` を
    付けると、ブラウザは**再確認すらしません** ── 入れ替えても
    共有モジュールだけが何日も古いまま残り、

        dragger?.clearSelection is not a function

    のように「入口は新しいのに、その中身が古い」形で壊れます
    (現場で実際に踏みました)。版が入っていないものは
    `no-cache`(=使う前に必ず確かめる)にします。ETag が付いているので
    中身が同じなら 304 が返るだけで、手元のサーバでは事実上ただです。
    """
    if request.path.startswith("/static/"):
        if request.args.get("v"):
            response.headers["Cache-Control"] = (
                f"public, max-age={STATIC_MAX_AGE}, immutable")
        else:
            response.headers["Cache-Control"] = "no-cache"
        return
    response.headers["Cache-Control"] = "no-store"
    # 発見的キャッシュを使う古いブラウザ向け。`no-store` を読まない
    # 実装でも、この2つがあれば控えない
    response.headers["Pragma"] = "no-cache"
    response.headers["Expires"] = "0"


def _error(code: str, message: str, field: str = "") -> dict:
    """エラー応答の形(設計書 §6.1)。文言はサーバが持つ。"""
    body = {"code": code, "message": message}
    if field:
        body["field"] = field
    return {"error": body}


# ------------------------------------------------------------------
# DB接続 (設計書 §3.5)
# ------------------------------------------------------------------
# **書く要求は1つずつ通す。**
#
# waitress はスレッドプールで動くので、要求は同時に走る。読むだけなら
# WAL があるので困らないが、書くほうが重なると次のことが起きる:
#
#   ・作業状態(`*_session` / `work_context`)はプロセスに1つしかない。
#     2つの要求が同時に書き換えると、片方の結果がもう片方に混ざる
#   ・同じ行を2か所から書くと、後から書いたほうが黙って勝つ
#   ・sqlite3 の書き込みロックに当たると `database is locked` で断られる
#
# マスタを画面から直せるようになって(VER2.1.0)、書く口が増えた。
# **通し方は単純でよい** ── この道具は1台のPCを1人が使う前提なので、
# 書く要求が重なるのは押し間違いか二重送信で、待たせても誰も困らない。
_WRITE_LOCK = threading.RLock()

# 書く要求が、前の書く要求の終わりを待つ上限(秒。VER4.8.115)。
# 前は**いつまでも**待った。前の要求が共有フォルダの応答待ちで止まると、後ろに並んだ要求が
# 受付のスレッドを1本ずつふさぎ、モード切替・心拍まで返らなくなる(フリーズ)。過ぎたら
# 「前の操作がまだ終わっていません」で断る(押した人は少し待って押し直せばよい)
WRITE_WAIT_SEC = 30.0
# いま書く錠を持っている要求(断るときにログへ書く)
_write_holder: dict = {}

# 直列化しないもの。**待たせてはいけない**種類の POST。
#   /api/jobs      … 進捗を見に行くだけ(長い処理の最中に呼ばれる)
#   /api/mode      … 画面の切り替え。DBを書かない
# 前方一致で見る
#   /api/alive     … 心拍。20秒ごとに来るので、待たせると自動終了が誤る
#   /api/pallet-fit/find・plan・check … パレット適合設定の見本づくり。**書かない**(共有を読むだけ。
#                    読むのに時間がかかっても、ほかの書く要求を待たせない。VER4.8.116)
_NO_LOCK_PREFIXES = ("/api/jobs", "/api/mode", "/api/log", "/api/alive",
                     "/api/client-error",
                     "/api/pallet-fit/find", "/api/pallet-fit/plan", "/api/pallet-fit/check")


def _is_write(req) -> bool:
    """その要求は「書く」か。**方法だけで決める** ── 経路ごとの表を
    持つと、画面を1つ足すたびに更新が要り、忘れたぶんだけ穴が開く。
    """
    if req.method in ("GET", "HEAD", "OPTIONS"):
        return False
    return not req.path.startswith(_NO_LOCK_PREFIXES)


def _register_db(app: Flask) -> None:
    """リクエストごとに1本開いて、終わったら閉じる。

    waitress はスレッドプールで動くため、`sqlite3` の接続を
    プロセス全体で共有できない(既定で `check_same_thread=True`)。
    WALは設定済みなので読み取りは書き込みとぶつからない。

    加えて、**書く要求は1つずつ通す**(上の `_WRITE_LOCK`)。
    """

    @app.before_request
    def _note_someone_is_here():                # noqa: ANN202 - Flaskのフック
        """**要求が来ている = 誰かが見ている。**

        自動終了は心拍(`/api/alive`)だけを見ていた。ところが画面を
        移ると、古いページの `pagehide` が「閉じました」を送り、新しい
        ページの最初の心拍が届くまでのあいだ**猶予の8秒が走り続ける**。
        頁の読み込みと ES モジュールの取得が続けば、そのあいだに猶予が
        切れる ── 現場で実際に起きた「使っている最中にフリーズして
        閉じた」がこれで、ログには

            08:41:15 画面が閉じました。8秒 待って終了します
            08:41:20 資材選択のセッションを開始しました   ← 使っている
            08:41:25 誰も見ていないので終了します

        と残っていた。真ん中の行が「見ている」証拠なのに、心拍だけを
        見ていたので届かなかった。

        心拍の届き方(`sendBeacon` は順番も時刻も保証しない)に頼らず、
        **要求そのものを在席の合図にする。**

        `/api/alive` だけは除く ── あちらは「閉じました」も同じ口で
        受けるので、ここで先に取り消すと閉じたことが伝わらない。
        """
        if request.path == "/api/alive":
            return
        watch = idle_exit.get()
        if watch is not None:
            # どの画面からの要求か(ヘッダ)。無ければ「どれかの画面」
            watch.beat(request.headers.get(screen_lock.HEADER, ""))

    @app.before_request
    def _take_write_lock():                     # noqa: ANN202 - Flaskのフック
        if _is_write(request):
            if not _WRITE_LOCK.acquire(timeout=WRITE_WAIT_SEC):
                holder = dict(_write_holder)
                log.warning("前の書く要求が %.0f秒 終わらないので断りました: %s(前の要求: %s。%.0f秒前から)",
                            WRITE_WAIT_SEC, request.path, holder.get("path", "?"),
                            time.monotonic() - holder.get("since", time.monotonic()))
                return jsonify({"error": {
                    "code": "busy",
                    "message": ("前の操作がまだ終わっていません(共有フォルダの応答を待っている"
                                "ことがあります)。少し待ってから、もう一度押してください。")}}), 503
            g.holds_write_lock = True
            _write_holder.update(path=request.path, since=time.monotonic())

    @app.teardown_request
    def _release_write_lock(_exc):              # noqa: ANN202 - Flaskのフック
        # **接続を閉じるより先に放す。** `teardown_request` は
        # `teardown_appcontext` より前に呼ばれる
        if g.pop("holds_write_lock", False):
            _WRITE_LOCK.release()

    @app.teardown_appcontext
    def _close_db(_exc):                        # noqa: ANN202 - Flaskのフック
        conn = g.pop("db", None)
        if conn is not None:
            conn.close()


def _register_static_version(app: Flask) -> None:
    """CSS/JS の URL に版を付ける。

    **入れ替えたら必ず取り直させる。** 配布はフォルダごとコピーなので、
    ファイル名は版が上がっても変わりません。ブラウザは同じURLの控えを
    持っているので、`Cache-Control` を無視する場面(戻る操作・
    オフライン復帰・企業のプロキシ)では**古い CSS が出続けます**。
    「アプリを入れ替えたのに見た目が古いまま」の正体がこれです。

    版は `config/app.json` ただ1つが出どころなので、**上げ忘れなければ
    必ず変わります**(上げ方は docs/変更履歴.md)。
    """
    stamp = app.config["VERSION"]

    @app.url_defaults
    def _stamp(endpoint, values):               # noqa: ANN202 - Flaskのフック
        if endpoint == "static" and "v" not in values:
            values["v"] = stamp


def get_db():
    """このリクエスト用のDB接続。`app` の外からは呼ばない。"""
    if "db" not in g:
        g.db = db.get_connection()
    return g.db


# ------------------------------------------------------------------
# ルーティング
# ------------------------------------------------------------------
def _register_routes(app: Flask) -> None:
    # このモジュールの `log` はロガーなので、画面のモジュールは別名で入れる
    from .routes import (catalog, health, inventory, layout, lot, master,
                         pending, selection, settings, spec_sheet, trace,
                         warehouse)
    from .routes import log as log_routes

    app.register_blueprint(health.bp)
    # 操作説明書(写真入り)。どのモードでも開ける
    from .routes import manual as manual_routes
    app.register_blueprint(manual_routes.bp)
    # パレット適合設定(別の窓の専用ページ)。**どのモードでも登録する** ── 直せるかどうかは
    # 要求のたびに権限と管理者認証で見る(`fit_setting.can_edit`。マスタ管理と同じ)
    from .routes import pallet_fit
    app.register_blueprint(pallet_fit.bp)
    # 部品カタログ。利用者向けではなく開発を進めるための見本帳
    app.register_blueprint(catalog.bp)
    # 設定画面は**どのモードでも**開ける。取り込みと書き戻し、そして
    # 「なぜこのモードしか選べないのか」を確かめる場所になる
    app.register_blueprint(settings.bp)
    # ログ(設定画面の「ログ」の面・画面のエラーの受け口)。後から追う手段は
    # どのモードでも要る
    app.register_blueprint(trace.bp)
    # マスタ管理は設定画面の中にある。**どのモードでも登録する** ──
    # 直せるかどうかはアクセス権限マスタの中身で決まり、その中身は
    # 動いている最中に変わる(この画面から入れられる)。起動時に決めて
    # しまうと食い違うので、要求のたびに見る(`app/routes/master.py`)
    app.register_blueprint(master.bp)
    # 発注の**一覧**は現場も資材も見る(現場は送った分、資材は受けた分)。
    # 出す・取り消すのは現場だけ、確認するのは資材だけなので、それぞれ
    # 別のブループリントに分けて `before_request` で断る
    app.register_blueprint(warehouse.bp)
    # **常に登録する。** いま現場モードかどうかは
    # `warehouse.field_only` の `before_request` が要求のたびに確かめる
    # (`mode:field` は誰でも持つ既定の権限なので、権限では分けない)
    app.register_blueprint(warehouse.field_only)

    grant: access_control.Grant = app.config["STARTUP_GRANT"]

    # 現場の画面。**起動時の権限によらず登録する**(VER4.8.108〜)。権限が無ければ
    # `_guard_field_screens` が要求のたびに 404 で断る ── 起動時に決めると、あとから
    # 現場モードを足しても開き直すまで画面が出なかった。**モードを切り替えられる**ので、
    # いま資材モードで開いていても URL は要る(レールに出すかは `shell.nav_items` がモードで決める)
    app.register_blueprint(log_routes.bp)
    # メモ(VER4.9.0。Excel 風。この PC だけに保存)
    from .routes import memo as memo_routes
    app.register_blueprint(memo_routes.bp)
    from .routes import rust_side
    app.register_blueprint(rust_side.bp)
    app.register_blueprint(selection.bp)
    app.register_blueprint(layout.bp)
    if not grant.allows_mode(modes.FIELD):
        log.info("現場モードの権限が無い状態で起動しています(現場の画面は権限を足せばその場で使えます)")
    # ロット検索は**どちらのモードにもある**(資材モードは届いた発注の
    # Lotを確かめる)。以前は現場の画面と一緒に現場モードの権限でだけ
    # 登録していたので、資材の権限しか無い端末では、レールに出ている
    # 「ロット検索」を押すと404だった。資材展開は資材モードでは出さない
    # (`routes/lot` がモードで決める)
    app.register_blueprint(lot.bp)
    # 包装仕様書の図面はロット検索の中でしか使わない
    app.register_blueprint(spec_sheet.bp)
    # 簡易在庫は**どちらのモードにもある**(資材モードでも在庫を見て、
    # 受け入れをする)。配置編集と払い出しは現場モードに限る ──
    # `inventory._field_only_writes` が要求のたびに確かめる
    app.register_blueprint(inventory.bp)

    if grant.allows_mode(modes.MATERIAL):
        log.info("資材モードの権限あり: 確認のエンドポイントを登録します")
    else:
        log.info("資材モードの権限が無い状態で起動しています(確認の操作は "
                "404になります。マスタ管理で権限を足せば、開き直さずに "
                "その場で使えるようになります)")
    # **常に登録する。** 権限の有無・いま資材モードかどうかは
    # `warehouse.material_only` の `before_request` が要求のたびに
    # 確かめる(`master.py` のマスタ管理と同じ形)。以前は起動時の
    # 権限だけで登録するかどうかを決めていたが、それだと権限を
    # あとから足しても、サーバプロセスを終了して起動し直すまで
    # 反映されなかった
    app.register_blueprint(warehouse.material_only)

    # レールに出ているのに中身がまだ無い画面へ、「準備中」の案内を置く。
    # **業務の画面を全部登録したあと**に呼ぶ(すでに実装済みのものを
    # 上書きしないよう、`shell.READY_SCREENS` を唯一の出どころにしている)
    pending.register(app)

    @app.errorhandler(404)
    def _not_found(_e):                         # noqa: ANN202 - Flaskのフック
        if request.path.startswith("/api/"):
            return jsonify(_error("not_found", "その操作はこのモードでは使えません")), 404
        # **画面のアドレスなら画面で答える。** 以前は JSON をそのまま返していたので、
        # 資材モードで資材選択のアドレス(古いブックマーク・1台でモードを切り替えた直後など)を
        # 開くと `{"error":{"code":"not_found","message":"\u30da…"}}` が出ていた(通し点検)
        from markupsafe import escape
        from flask import url_for
        mode_label = modes.label(current_mode())
        html = (
            '<!doctype html><html lang="ja"><head><meta charset="utf-8">'
            '<meta name="viewport" content="width=device-width, initial-scale=1">'
            "<title>画面がありません</title>"
            f'<link rel="stylesheet" href="{url_for("static", filename="css/tokens.css")}">'
            "<style>body{margin:0;background:var(--ground);color:var(--ink);"
            "font-family:'Meiryo UI','Yu Gothic UI',sans-serif;font-size:var(--fs-lg);line-height:1.8}"
            "main{max-width:640px;margin:12vh auto;padding:24px 28px;background:var(--surface);"
            "border:1px solid var(--rule);border-radius:12px}h1{margin:0 0 8px;font-size:var(--fs-xl)}"
            "a{color:var(--accent);font-weight:700}code{font-size:var(--fs-sm)}</style></head><body><main>"
            "<h1>この画面はありません</h1>"
            f"<p><code>{escape(request.path)}</code> は"
            f"{escape(mode_label) + 'モードでは' if mode_label else 'この端末では'}使えない画面か、"
            "アドレスが違います。</p>"
            '<p><a href="/">最初の画面へ戻る</a></p></main></body></html>')
        return html, 404, {"Content-Type": "text/html; charset=utf-8"}
