"""取り込み (取り込み元 → 手元) ── **総入れ替え**

手元のDBは取り込み元の写しで、取り込みは1テーブルまるごとの入れ替え。
だから**手元を直しても次の取り込みで消える** ── 直すときは取り込み元を
直す(`master_admin`)。

送っていない書き戻しがある表は、入れ替える前に送る。順番を逆にすると
手元の未送信分が消える。
"""
from __future__ import annotations

import sqlite3
import time
from pathlib import Path
from dataclasses import dataclass, field
from typing import Any, Callable, Iterable, Optional

from . import config, db, import_diag, import_specs, lot_service, outbox_sync, source_db
from .logging_utils import get_logger
# **他の段は名前ではなくモジュールで呼ぶ。** こうしておくと、差し替え
# (試験の stub)の当て先が持ち主の1か所で済む ── 名前で取り込むと、
# 取り込んだ側それぞれに当てないと効かない
from . import sync_sources
from . import sync_writeback
from .sync_sources import Progress, SyncError, _noop_progress
from .sync_writeback import WRITEBACK_SPECS

log = get_logger("data_sync.import")

# ==================================================================
# 取り込み (取り込み元 → 手元)
# ==================================================================
@dataclass
class ImportResult:
    """1回の取り込みの結果。画面に出すためのまとめ。"""

    imported: dict[str, int] = field(default_factory=dict)
    skipped: dict[str, int] = field(default_factory=dict)
    errors: list[str] = field(default_factory=list)
    # 失敗ではないが伝えたいこと(任意テーブルが元に無い、など)。
    # `errors` に混ぜると取り込みが「失敗」と出て、直すべき問題が埋もれる
    notes: list[str] = field(default_factory=list)
    # **取り込んだが、元のファイルに無い列があった**(その列は空で入っている)。
    # 以前は `errors` に入れていたので、12,509件入ったのに「失敗」「取り込め
    # ませんでした」と出て、どれが読めていないのか分からなかった(現場の声:
    # 「どれがよめてねぇの？」)。取り込み自体は済んでいるので失敗にはせず、
    # 何が空なのかを別の見出しで言う。鍵の列が無いときは取り込まないので、
    # そちらはこれまでどおり `errors`
    warnings: list[str] = field(default_factory=list)
    # 取り込み元に無かった任意テーブル。**1行にまとめて言う**ため
    # `notes` とは別に持つ。閾値マスタを足して8表になり、1表1行だと
    # 案内だけで8行になって、本当に直すべき問題が埋もれた
    missing_optional: list[str] = field(default_factory=list)
    # **読めなかった**表(無いのではなく、読めなかった・書けなかった)。VER4.8.122
    # これが1つでもある取り込みは「いまの姿で読んだ」と覚えない(次にやり直す)
    unreadable: list[str] = field(default_factory=list)

    @property
    def total(self) -> int:
        return sum(self.imported.values())

    @property
    def ok(self) -> bool:
        return not self.errors

    def merge(self, other: "ImportResult") -> "ImportResult":
        self.imported.update(other.imported)
        self.skipped.update(other.skipped)
        self.errors.extend(other.errors)
        self.notes.extend(other.notes)
        self.warnings.extend(other.warnings)
        self.missing_optional.extend(other.missing_optional)
        self.unreadable.extend(other.unreadable)
        return self

    def summary(self) -> str:
        if not self.imported and self.errors:
            return "取り込めませんでした:\n" + "\n".join(self.errors)
        lines = [f"{len(self.imported)}テーブル / 合計{self.total}件を取り込みました。"]
        for table, count in self.imported.items():
            note = f"({self.skipped[table]}件スキップ)" if self.skipped.get(table) else ""
            lines.append(f"  {table}: {count}件{note}")
        if self.errors:
            lines.append("")
            lines.append("次のテーブルは取り込めませんでした:")
            lines.extend(f"  {e}" for e in self.errors)
        if self.warnings:
            lines.append("")
            lines.append("取り込みましたが、元のファイルに無い列は空のままです"
                         "(取り込み元の変換で列が変わったのかもしれません):")
            lines.extend(f"  {w}" for w in self.warnings)
        if self.missing_optional:
            lines.append("")
            lines.append(f"  取り込み元に無かった表({len(self.missing_optional)}件、"
                         f"無くても動きます): "
                         + ", ".join(self.missing_optional))
        if self.notes:
            lines.append("")
            lines.extend(f"  {n}" for n in self.notes)
        return "\n".join(lines)

# 書き戻す表(手元で行が増え、共有へ送る表)。取り込みでは、未送信の確かめと
# 送信済みの記録を入れ替えと同じトランザクションで行う(`import_tables`)
def _asked(conn: sqlite3.Connection, result: ImportResult, what: str, path: Optional[Path], *,
           progress: Optional[Progress] = None, **fields: Any) -> ImportResult:
    """取り込みを外枠に頼んで、結果を `result` に足す(長くかかった・マスタが変わった、の知らせは Python の1か所)。"""
    from . import master_state, shell_events, trouble
    folders, stems = source_db.ledger_places()
    got = shell_events.ask(what, conn=conn, ledger={"folders": [str(f) for f in folders], "stems": sorted(stems)}, path=str(path) if path else "", now=db.now_db_string(), wait=3600.0,
                           diag=str(import_diag.path_for()), progress=progress, **fields)
    part = ImportResult(imported=dict(got["imported"]), skipped=dict(got["skipped"]), errors=got["errors"], notes=got["notes"],
                        warnings=got["warnings"], missing_optional=got["missing_optional"], unreadable=got["unreadable"])
    result.merge(part)
    if path is not None:
        trouble.slow_import(log, f"{Path(path).name} の取り込み", sum(s for _t, s in got["parts"]), dict(got["parts"]))
    master_state.touch(part.imported.keys())
    return result


_WRITEBACK_BY_TABLE = {spec.sqlite_table: spec for spec in WRITEBACK_SPECS}


class _UnsentRows(Exception):
    """入れ替える直前に、まだ送っていない行・印が見つかった(取り込みを見送る)。"""

    def __init__(self, count: int) -> None:
        super().__init__(count)
        self.count = count


class _LockLost(Exception):
    """確かめるあいだに取り込みの錠(`BEGIN IMMEDIATE`)が外れた(入れ替えを見送る)。"""


def _still_unsent(conn: sqlite3.Connection, spec: outbox_sync.WriteBackSpec) -> int:
    """まだ送っていない行と印の数。数えられなければ「ある」(1)と答える(消さない側へ倒す)。

    **取り込みの錠を持ったまま数える。** 同期記録の表は取引の前に用意済み(`import_tables`)なので、
    ここでは用意しない(`ensure=False`)。用意する `ensure_sync_table` は確定するので、ここで通ると
    錠が外れ、そのすきに画面で書いたコメント・発注を入れ替えで消していた(VER4.8.80。all-tools と共通の不具合 ①)
    """
    total = 0
    for count in (outbox_sync.unsent_tables(conn, [spec], ensure=False),
                  outbox_sync.unpushed_mark_tables(conn, [spec])):
        total += count.get(spec.sqlite_table, 0)
    return total


def import_tables(
    conn: sqlite3.Connection,
    source_path: Path,
    specs: dict[str, list[tuple[str, str, Callable[[Optional[str]], Any]]]],
    *,
    source_table: str = "",
    required: Optional[dict[str, tuple[str, ...]]] = None,
    blank_is_missing: Optional[dict[str, tuple[str, ...]]] = None,
    optional: Optional[frozenset[str]] = None,
    fallbacks: Optional[dict[Any, Any]] = None,
    result: Optional[ImportResult] = None,
    progress: Optional[Progress] = None,
    progress_range: tuple[int, int] = (0, 100),
) -> ImportResult:
    """取り込み元の表を手元へ総入れ替えで取り込む。

    `specs` は「手元の列名, 取り込み元の列名, 変換関数」の並び。
    1テーブルが失敗しても他は続ける(現場では「全部止まる」より
    「入るものは入る」ほうが役に立つ)。

    `required` は値が `None` の行を、`blank_is_missing` は加えて
    **空文字の行も**落とす。`to_text` は空を `""` で返すので、
    権限コードのように空では意味を成さない列は後者で撥ねる。
    """
    result = result or ImportResult()
    from . import shell_events
    if shell_events.asking("業2"):                 # 表を書き換えるのは外枠(docs/Rust移行台帳.md)
        group = "lots" if source_table else "tables"
        return _asked(conn, result, "import_tables", Path(source_path), group=group, tables=list(specs),
                      progress=progress, range=list(progress_range))
    required = required or {}
    blank_is_missing = blank_is_missing or {}
    optional = optional or frozenset()
    fallbacks = fallbacks or {}
    notify = progress or _noop_progress
    start_pct, end_pct = progress_range
    span = max(end_pct - start_pct, 0)

    # **取り違え防止**: 書き戻す表を取り込むときは、手元の中身がどの共有マスタのものかを
    # 確かめる(`shared_link`)。前の共有向けにまだ送っていない物を残したまま、別の共有から
    # 書き戻す表を入れると、2つの共有の中身が混ざる ── そのときは書き戻す表を入れない
    blocked_why = ""
    if any(t in _WRITEBACK_BY_TABLE for t in specs):
        from . import shared_link
        link = shared_link.bind(conn, Path(source_path))
        blocked_why = link.why()

    # 表ごとにかかった秒数(長ければ画面の記録に出す。VER4.8.121。`trouble.slow_import`)
    began = time.monotonic()
    marks: list[tuple[str, float]] = []
    from . import work_status
    for index, (table, spec) in enumerate(specs.items()):
        marks.append((table, time.monotonic()))
        work_status.step(f"{table} を取り込んでいます", done=index + 1, total=len(specs))
        if blocked_why and table in _WRITEBACK_BY_TABLE:
            result.errors.append(f"{table}: 取り込みを見送りました ── {blocked_why}")
            continue
        # テーブル単位で進める。読み取りが一番時間を食うので、その前に出す
        step_pct = start_pct + span * index // len(specs) if specs else start_pct
        step_message = f"{table} を読み込み中..."
        if specs:
            notify(step_pct, step_message)
        # 診断記録用に、取り込む前の手元の姿を控える(`import_diag`)
        before = import_diag.local_count(conn, table)
        lots_before = (import_diag.lot_numbers(conn, table)
                       if table in import_specs.LOT_IMPORT_SPECS else None)
        try:
            rows = sync_sources.read_table(source_path, source_table or table)
        except SyncError as exc:
            missing = source_db.is_missing_error(str(exc))
            if not missing:
                # **読めなかった**(無いのではない)。任意の表でも「無い」とは言わない(VER4.8.122)
                result.unreadable.append(table)
            if table in optional and missing:
                # 無くてよい表。失敗として数えると、毎回「失敗」と出て
                # 本当に直すべき問題が埋もれる
                log.info("%s: 取り込み元にありません(任意)", table)
                result.missing_optional.append(table)
                import_diag.write(f"  [{table}] 取り込み元にありません(任意)")
                continue
            log.warning("%s: 読み取り失敗 %s", table, exc)
            result.errors.append(f"{table}: {exc}")
            import_diag.table_report(
                table, source_path, source_rows=0, missing=[], lacking_ok=[],
                extra=[], imported=None, skipped={}, skipped_samples=[],
                before=before, after=before, error=f"読めません: {exc}")
            # 段の文言(step_message)は変えず、いまの段が失敗したとだけ伝える。
            # そうしないと、レーンの各段は最後の段しか失敗を示せず、
            # 「取り込みは失敗したのに、どの段も完了のまま」に見える
            notify(step_pct, step_message, ok=False)
            continue
        if not rows:
            result.imported[table] = 0
            # **0行の表は手元を消さない**(総入れ替えしない)。診断に残す
            import_diag.write(f"  [{table}] ← {Path(source_path).name}  元が0行"
                              f"(手元の {before}件はそのまま)")
            continue

        # **元に無い列があれば先に言う。**
        # `row.get()` は無い列を None にするので、上流が列名を変えても
        # 取り込み自体は「成功」してしまい、中身だけが空になる。
        # 実際、仕掛ロットの列名が半角カナから全角に変わっていた写しで
        # 2,159件が**ロット番号だけ空**のまま入り、一覧が1件になった。
        present = set(rows[0].keys())
        may_lack = import_specs.OPTIONAL_COLUMNS.get(table, frozenset())
        missing = [src for _col, src, _conv in spec
                   if src not in present and src not in may_lack]
        lacking_ok = sorted(src for _col, src, _conv in spec
                            if src not in present and src in may_lack)
        if lacking_ok:
            log.info("%s: 元に無い列(無くても動く): %s", table, lacking_ok)
        wanted = {src for _col, src, _conv in spec}
        extra = sorted(present - wanted)

        def report(**kw: Any) -> None:
            import_diag.table_report(
                table, source_path, source_rows=len(rows), missing=missing,
                lacking_ok=lacking_ok, extra=extra, before=before,
                lots_before=lots_before, **kw)
        if missing:
            key_sources = {src for col, src, _conv in spec
                           if col in required.get(table, ())}
            lost_keys = [m for m in missing if m in key_sources]
            note = (f"{table}: 元のファイルに無い列があります: "
                    f"{', '.join(missing)}")
            if lost_keys:
                # 鍵の列が無いなら**入れない**。空の鍵で総入れ替えすると、
                # それまで使えていたデータまで消える
                result.errors.append(
                    note + f" ── {', '.join(lost_keys)} が無いので取り込みません")
                log.warning("%s: 鍵の列が無いため取り込みを見送りました: %s",
                            table, lost_keys)
                notify(step_pct, step_message, ok=False)
                report(imported=None, skipped={}, skipped_samples=[], after=before,
                       error=f"鍵の列 {', '.join(lost_keys)} が無い(手元はそのまま)")
                continue
            result.warnings.append(note)
            log.warning("%s: 元に無い列: %s", table, missing)

        columns = [c[0] for c in spec]
        outbox = _WRITEBACK_BY_TABLE.get(table)
        # 書き戻す表は、取り込んだ行に「取込」の印を付ける。**この印の行は送らない**
        # (`outbox_sync.WriteBackSpec.origin_column`)
        origin = ([outbox.origin_column] if outbox is not None and outbox.origin_column
                  else [])
        placeholders = ", ".join("?" for _ in columns + origin)
        col_list = ", ".join(f"[{c}]" for c in columns + origin)
        keys = required.get(table, ())
        blanks = blank_is_missing.get(table, ())

        imported = skipped = 0
        why_skipped = {"鍵が無い": 0, "鍵が空欄": 0}
        samples: list[str] = []
        if outbox is not None:
            outbox_sync.ensure_sync_table(conn)   # コミットするので、トランザクションの前に
        try:
            with conn:
                if outbox is not None:
                    # **書き戻す表は、確かめる・入れ替える・送信済みにする、を1つの
                    # トランザクションで。** あいだが空くと、
                    #   - 確かめた後に増えた行(いま書いたコメント)を入れ替えで消す
                    #   - 入れ替えた後・送信済みにする前に、裏の書き戻しが取り込んだ
                    #     行をぜんぶ未送信と見て共有へ送り直す(表まるごと倍になる)
                    # IMMEDIATE で書き込みを先に押さえ、裏の予約(`claim_rows`)を待たせる
                    if not conn.in_transaction:
                        conn.execute("BEGIN IMMEDIATE")
                    waiting = _still_unsent(conn, outbox)
                    if waiting:
                        raise _UnsentRows(waiting)
                    if not conn.in_transaction:
                        # **錠が外れていたら入れ替えない**(VER4.8.80)。確かめた後に書かれた行を
                        # 消すおそれがある。手元はそのまま、次の取り込みで入れ替える
                        raise _LockLost()
                conn.execute(f"DELETE FROM [{table}]")
                for number, row in enumerate(rows, start=1):
                    values = {col: conv(row.get(src)) for col, src, conv in spec}
                    lacking = [k for k in keys if values[k] is None]
                    blank = [k for k in blanks if str(values[k]).strip() == ""]
                    if lacking or blank:
                        skipped += 1
                        why_skipped["鍵が無い" if lacking else "鍵が空欄"] += 1
                        if len(samples) < import_diag.SAMPLE:
                            samples.append(f"{number}行目({','.join(lacking or blank)})")
                        continue
                    conn.execute(
                        f"INSERT INTO [{table}] ({col_list}) VALUES ({placeholders})",
                        [values[col] if values[col] is not None else fallbacks.get(conv)
                         for col, _src, conv in spec]
                        + [outbox_sync.ORIGIN_IMPORTED for _ in origin])
                    imported += 1
                if outbox is not None:
                    outbox_sync.record_all_sent(conn, outbox)
        except _LockLost:
            log.error("%s: 取り込みの錠が途中で外れたため総入れ替えを見送り", table)
            result.errors.append(
                f"{table}: 取り込みの錠が途中で外れたため入れ替えを見送りました"
                "(手元はそのまま。次の取り込みで入れ替えます)")
            report(imported=None, skipped={}, skipped_samples=[], after=before,
                   error="取り込みの錠が外れた(手元はそのまま)")
            continue
        except _UnsentRows as unsent:
            log.warning("%s: 未送信 %s件のため総入れ替えを見送り", table, unsent.count)
            result.errors.append(
                f"{table}: 未送信の行が残っているため取り込みを見送りました"
                "(送れたあとの取り込みで入れ替えます)")
            report(imported=None, skipped={}, skipped_samples=[], after=before,
                   error=f"未送信 {unsent.count}件(手元はそのまま)")
            continue
        except sqlite3.Error as exc:
            log.exception("%s: 取り込み中にエラー", table)
            result.errors.append(f"{table}: {exc}")
            result.unreadable.append(table)
            notify(step_pct, step_message, ok=False)
            report(imported=None, skipped={}, skipped_samples=[],
                   after=import_diag.local_count(conn, table),
                   error=f"書き込み中のエラー: {exc}(手元は元のまま)")
            continue

        result.imported[table] = imported
        if skipped:
            result.skipped[table] = skipped
        report(imported=imported, skipped=why_skipped, skipped_samples=samples,
               after=import_diag.local_count(conn, table),
               lots_after=(import_diag.lot_numbers(conn, table)
                           if lots_before is not None else None))
        log.info("%s: %s件取り込み(%s件スキップ)", table, imported, skipped)
    notify(end_pct, "")
    ended = time.monotonic()
    parts = {name: (marks[i + 1][1] if i + 1 < len(marks) else ended) - at
             for i, (name, at) in enumerate(marks)}
    log.info("取り込みにかかった時間: %.1f秒(%s)", ended - began, Path(source_path).name)
    from . import trouble
    trouble.slow_import(log, f"{Path(source_path).name} の取り込み", ended - began, parts)
    # 手元の表が入れ替わった。写しを持つところ・開いている画面が読み直す(VER4.8.95)
    from . import master_state
    master_state.touch(result.imported.keys())
    return result


def _import_patterns(conn: sqlite3.Connection, path: Path,
                     result: ImportResult) -> None:
    """実績を取り込む。取り込み元に表がまだ無いのは失敗ではない。"""
    from . import pattern_sync
    outcome = pattern_sync.import_from(conn, path)
    if outcome.error:
        result.errors.append(f"{config.TBL_PT_HEADER}: {outcome.error}")
    elif outcome.skipped_reason:
        result.errors.append(
            f"{config.TBL_PT_HEADER}: 取り込みを見送りました({outcome.skipped_reason})")
    elif not outcome.missing:
        # 取り込み元と同じになった実績の数(変わった分だけ書くので、書いた数ではない。VER4.8.118)
        result.imported[config.TBL_PT_HEADER] = outcome.in_sync


def _import_master(conn: sqlite3.Connection, source_path: Optional[Path] = None,
                  *, kanban_path: Optional[Path] = None,
                  threshold_path: Optional[Path] = None,
                  progress: Optional[Progress] = None,
                  progress_range: tuple[int, int] = (0, 100)) -> ImportResult:
    """梱包資材マスタを取り込む。パスを省略すると設定のフォルダから探す。

    取り込みは総入れ替えなので、**まだ送っていない行が
    消えてしまわないように**、書き戻し対象のテーブルは先に送ってから
    読み直す。送れなかったときはそのテーブルだけ取り込みを見送る
    (取り込み元が正となるが、こちらの未送信分を失うほうが困る)。

    【看板マスタは別ファイル】
    `import_specs.KANBAN_TABLES`(Form状態管理・看板_*)は梱包資材マスタ
    ではなく看板マスタ.sqlite3(`kanban_path` 省略時は
    `sync_sources.find_kanban_db()`)から読む。見つからなければテーブルごとに8件の
    エラーを出すのではなく、案内を1件だけ `notes` に足す
    (アクセス権限と違い機能そのものが任意なわけではないが、
    分けたばかりで置き場所が未設定の端末が多いうちは
    「毎回失敗」に見せないため)。

    【パレット閾値マスタも別ファイル】
    `import_specs.THRESHOLD_TABLES`(PalletDakeThreshold ほか7表)は
    PalletThresholdMaster.sqlite3 から読む。移植元(VBA)が閾値だけを
    別ファイルに持っていて、現場の写しもその形で配られているため
    (現場の指摘:「取り込み元にパレット閾値の条件がないのでテーブルを
    読み込めていない」)。見つからないときの扱いは看板マスタと同じ。
    """
    path = source_path or sync_sources.find_material_db()
    import_diag.describe_file("梱包資材マスタ", path, [config.master_db_dir()])
    if path is not None:
        import_diag.write("    表と行数: " + _counts_text(path))
    if path is None:
        result = ImportResult()
        result.errors.append(sync_sources.material_db_missing_why())
        return result

    log.info("マスタ取り込み開始: %s", path)
    # 発火条件の表(プロテック条件・パレット限定条件)が取り込み元に無ければ、初期値入りで作る
    # (`master_schema.ensure_rule_tables`)。作れなくても取り込みは続ける(手元の初期値で動く)
    from . import master_schema
    created_notes = master_schema.ensure_rule_tables(conn, path)
    apart = import_specs.KANBAN_TABLES | frozenset(import_specs.THRESHOLD_TABLES)
    specs = {t: s for t, s in import_specs.IMPORT_SPECS.items()
             if t not in apart}
    kanban_specs = {t: s for t, s in import_specs.IMPORT_SPECS.items()
                    if t in import_specs.KANBAN_TABLES}
    threshold_specs = {t: s for t, s in import_specs.IMPORT_SPECS.items()
                       if t in import_specs.THRESHOLD_TABLES}
    result = ImportResult()

    unsent = sync_writeback._unsent_writeback_tables(conn)
    if unsent:
        flushed = sync_writeback.write_back(conn, path)
        unsent = sync_writeback._unsent_writeback_tables(conn)
        for table in unsent:
            specs.pop(table, None)
            reason = flushed.skipped_reason or "取り込み元へ送れなかった行があります"
            result.errors.append(
                f"{table}: 未送信の行が残っているため取り込みを見送りました"
                f"({reason})")
            log.warning("%s: 未送信 %s件のため総入れ替えを見送り", table, unsent[table])

    # 梱包資材マスタ / 看板マスタ / 閾値マスタで進捗の帯を分ける
    # (テーブル数の比で配分)
    start_pct, end_pct = progress_range
    total_tables = max(len(specs) + len(kanban_specs) + len(threshold_specs), 1)
    span = end_pct - start_pct
    split_pct = start_pct + span * len(specs) // total_tables
    split2_pct = split_pct + span * len(kanban_specs) // total_tables

    result.notes.extend(created_notes)
    result = import_tables(
        conn, path, specs,
        required=import_specs.REQUIRED_KEY_COLUMNS,
        blank_is_missing=import_specs.BLANK_IS_MISSING,
        optional=import_specs.OPTIONAL_TABLES,
        fallbacks=import_specs.NULL_FALLBACKS, result=result,
        progress=progress, progress_range=(start_pct, split_pct))

    kanban_source = kanban_path or sync_sources.find_kanban_db()
    import_diag.describe_file("看板マスタ", kanban_source, [config.kanban_db_dir()])
    if kanban_source is None:
        log.info("看板マスタが見つかりません(%s): %s",
                 config.kanban_db_dir(), config.KANBAN_DB_NAME)
        result.notes.append(
            f"{config.KANBAN_DB_NAME} が見つかりません(探した場所: "
            f"{config.kanban_db_dir()})。見つかると Form状態管理・"
            "看板_*(在庫薄警告)の8テーブルが取り込まれます。")
    else:
        log.info("看板マスタ取り込み: %s", kanban_source)
        result = import_tables(
            conn, kanban_source, kanban_specs,
            required=import_specs.REQUIRED_KEY_COLUMNS,
            blank_is_missing=import_specs.BLANK_IS_MISSING,
            fallbacks=import_specs.NULL_FALLBACKS, result=result,
            progress=progress, progress_range=(split_pct, split2_pct))

    threshold_source = threshold_path or sync_sources.find_threshold_db()
    import_diag.describe_file("パレット閾値マスタ", threshold_source,
                              [config.master_db_dir()])
    if threshold_source is None:
        log.info("パレット閾値マスタが見つかりません(%s): %s",
                 config.threshold_db_dir(), config.THRESHOLD_DB_NAME)
        result.notes.append(
            f"{config.THRESHOLD_DB_NAME} が見つかりません(探した場所: "
            f"{config.threshold_db_dir()})。見つかるとパレット適合閾値の"
            "7テーブルが取り込まれます。いまは手元に入れてある"
            "基準表の初期値で動いています。")
    else:
        log.info("パレット閾値マスタ取り込み: %s", threshold_source)
        result = import_tables(
            conn, threshold_source, threshold_specs,
            required=import_specs.REQUIRED_KEY_COLUMNS,
            blank_is_missing=import_specs.BLANK_IS_MISSING,
            fallbacks=import_specs.NULL_FALLBACKS, result=result,
            progress=progress, progress_range=(split2_pct, end_pct))

    # 実績(ヘッダ+明細)は専用の取り込み(`pattern_sync`)。送れていない
    # ものが残っていれば、上の関門と同じく入れ替えない
    if config.TBL_PT_HEADER not in unsent:
        _import_patterns(conn, path, result)

    # 二重登録の防止(送信IDの一意インデックス)。取り込み元が変換し直した
    # ファイルに差し替わると索引が消えるので、取り込むたびに確かめて作る
    # (`sync_writeback.ensure_guards`)。作れなくても取り込みは続ける
    try:
        guard_lines = sync_writeback.ensure_guards(path)
    except Exception as exc:                       # noqa: BLE001 - 取り込みは止めない
        log.exception("二重登録の防止を用意できませんでした")
        guard_lines = [f"二重登録の防止: 用意できませんでした({exc})"]
    for line in guard_lines:
        import_diag.write(f"  {line}")
        result.notes.append(line)

    # **取り込んだ行は、取り込み元から来た行。** 送り返す必要はない ──
    # 送信済みの記録は `import_tables` が入れ替えと同じトランザクションで付けている。
    # ここで後から付け直すと、そのあいだに書いた行まで「送信済み」に化けて送られない

    # **中身が同じ行がないか、読んだついでに数える。**
    # 取り込みのたびに倍になる不具合(〜VER2.2.0)は、現場からは見えて
    # いなかった。ここで数えておけば、同じ種類の事故を早く見つけられる
    for spec in WRITEBACK_SPECS:
        if spec.sqlite_table not in result.imported:
            continue
        same = duplicate_count(conn, spec.sqlite_table, spec.key_column)
        if same:
            result.notes.append(
                f"{spec.sqlite_table}: 中身が同じ行が {same}件 あります"
                "(設定の「--fix を実行(重複を消す)」で消せます)")

    # 取り込んだ直後に適合範囲を計算し直す。
    #
    # 取り込み元の値は `RunUpdatePalletAll` が走ったあとだと現物サイズより
    # 広がっていることがあり(上限のクランプが抜けているため)、そのまま
    # 使うと現物に載らないパレットが検索に乗ってしまう。こちらで計算し直せば
    # 取り込み元がどうなっていても手元の値は正しくなる。
    if "PalletMaster" in result.imported and result.imported["PalletMaster"]:
        from . import pallet_service
        summary = pallet_service.recompute_fit_ranges(conn)
        if not summary.ok:
            result.errors.append(f"適合範囲の再計算: {summary.error}")
        else:
            # 内訳まで残す。「取り込んだのに候補が出ない」の問い合わせで、
            # 何件がどう直ったのかをログだけで追えるようにする
            log.info("適合範囲を再計算しました(%s行): %s", summary.total,
                     " / ".join(f"{name}={count}"
                                for name, count in summary.counts()))

    # いまの姿で読んだ、と覚えておく。**起動直後の見張りが、取り込んだ
    # ばかりのものをもう一度取り込みに行かないため**。読めなかった表があれば覚えない(VER4.8.122)
    if not result.unreadable:
        sync_sources.note_source_read(path)
    return result

def duplicate_count(conn: sqlite3.Connection, table: str,
                    key_column: str = "") -> int:
    """手元の作業用DBの表で、**中身が同じ行**の数(1件目は数えない)。

    「同じ」の決め方は `dedupe` の1か所だけ(設定の警告・`--fix`・`scripts/dedupe_writeback.py`
    が同じ数え方になる)。取り込みと同じ形にそろえてから、比べなくてよい列(管理番号・
    送信ID・取込元管理番号・印未反映・作成元)を除いた全部の列で比べる。
    `key_column` は昔の呼び方のなごり(管理番号・id はもともと比べない)。
    """
    from . import dedupe
    try:
        counted = dedupe.count_conn(conn, table, shared=False)
    except sqlite3.Error:                         # 表が無い(古い手元DB・設定画面を組むだけ)
        return 0
    return len(counted.drop)


def _import_lot_ledger(conn: sqlite3.Connection, directory: Optional[Path] = None,
                      *, progress: Optional[Progress] = None,
                      progress_range: tuple[int, int] = (0, 100)) -> ImportResult:
    """仕掛台帳(SIKALOT/SIKAHIKI/SIKAODR)を取り込む。

    3ファイルともテーブル名は「仕掛」なので、1ファイルずつ対応する
    SQLiteテーブルへ入れる。見つからないファイルは飛ばす
    (共有に届かない端末でも、届いた分だけは最新になる)。
    """
    result = ImportResult()
    found = sync_sources.find_lot_dbs(directory)
    second = sync_sources.find_second_lot_dbs() if directory is None else {}
    searched = ([directory] if directory is not None
                else sync_sources.lot_search_dirs())
    for table, filename in config.LOT_DB_FILES.items():
        import_diag.describe_file(f"仕掛台帳 {filename}", found.get(table), searched)
    if not found:
        # **どこで何が見えたかまで言う。** 置いてあるのに「見つかりません」と出たとき、
        # フォルダに届いていないのか・名前が違うのかが分からなかった(現場の声)
        names = list(config.LOT_DB_FILES.values())
        # 2つ目はそのフォルダで探した名前(2つ目のファイル名)で言う
        seen = [sync_sources.describe_dir(d, sync_sources.lot_names_for(d)) for d in searched]
        result.errors.append(
            "仕掛台帳(" + "・".join(names) + ")が第1パスに見つかりません。見た場所:\n  "
            + "\n  ".join(seen))

    start_pct, end_pct = progress_range
    span = max(end_pct - start_pct, 0)
    for index, (table, path) in enumerate(found.items()):
        import_lot_table(
            conn, table, path, second.get(table), result=result, progress=progress,
            progress_range=(start_pct + span * index // len(found),
                            start_pct + span * (index + 1) // len(found)))
    # 第1パスに無い(フォルダに届かない・ファイルが無い)表。手元は入れ替えず、3回続いたら手元に無い分だけ第2パスから
    first_reachable = directory is not None or source_db.listing_of(config.lot_db_dir()) is not None
    for table in [t for t in config.LOT_DB_FILES if t not in found]:
        why = "ファイルがありません" if first_reachable else "フォルダに届きません"
        if directory is None:
            first_unavailable(conn, table, second.get(table), why, result)
        result.errors.append(
            f"{config.LOT_DB_FILES[table]} が第1パスに無いため {table} は入れ替えていません({why})")
    # 保守タブで作ったテストロット(この PC だけ)は、取り込みで入れ替わった表へ入れ直す(VER4.9.6)
    from . import test_lots
    test_lots.reapply(conn)
    return result


# 2つ目の置き場所から足すときの「同じもの」の見分け方(手元の列名)。
# ロットの表はロット番号、受注の表は受注番号。1つ目にあるものは1つ目を正とする
LOT_MERGE_KEYS: dict[str, str] = {
    "仕掛ロット": "ロット番号",
    "仕掛引当": "ロット番号",
    "仕掛受注": "受注番号",
}


# BOX寸法の候補(`仕掛ロット_2つ目`)。1つ目のロットで BOX最終実績_板厚・板幅・板丈 の
# どれかが空(取り込みで空欄は 0 になる)、または BOX最終実績_設備名 が HOT
# (`lot_service.BOX_FINAL_UNUSABLE_EQUIPMENT`。その寸法は使うに値しない)なら、
# 2つ目の SIKALOT の同じロットの行を控える。
# **2つ目で読むのは BOX設計_板厚・板幅・板丈**(現場の指定。BOX最終実績ではない)。工程の行ごとに
# 値が違うので、BOX設計_設備名 で選べるようにする。1つ目と2つ目の SIKALOT は**列の中身が違う**ので、
# 取り込み元の列名でその行を読む。3つのどれにも値が無い行は控えない(0 は 0 のまま控える)
BOX_CHOICE_TABLE = "仕掛ロット_2つ目"
# 設計_設備ｺｰｽ の列が無いファイル(2つ目の圧縮版 SIKALOT)から入ったロット。BOX かどうか
# 決められないので、ロット情報の画面で製造寸法に断り書きを付ける(現場の判断「つなぎなので案2」。
# 圧縮版に 設計_設備ｺｰｽ・実績_設備ｺｰｽ が入れば、ここには何も入らなくなる)
COURSE_UNKNOWN_TABLE = "仕掛ロット_コース不明"
BOX_DIMENSIONS = ("板厚", "板幅", "板丈")
BOX_CHOICE_SOURCE = "BOX設計"


def _course_source() -> str:
    """設計_設備コースの取り込み元の列名(`ｺｰｽ` は半角カナ)。"""
    return next(src for col, src, _conv in import_specs.LOT_IMPORT_SPECS["仕掛ロット"]
                if col == "設計_設備コース")


def _lacks_course(path: Path) -> bool:
    """その SIKALOT に 設計_設備ｺｰｽ の列が無いか(2つ目の圧縮版)。読めなければ「無い」とは言わない。"""
    try:
        columns = source_db.columns(path, import_specs.LOT_SOURCE_TABLE)
    except (source_db.SourceError, sqlite3.Error):
        return False
    return bool(columns) and _course_source() not in columns


def _mark_course_unknown(conn: sqlite3.Connection, lots: Optional[Iterable[str]] = None) -> None:
    """BOX かどうか決められないロットを控える。`lots` を省くと手元の仕掛ロット全部。"""
    with conn:
        if lots is None:
            conn.execute(f"INSERT OR IGNORE INTO [{COURSE_UNKNOWN_TABLE}] (ロット番号)"
                         " SELECT DISTINCT ロット番号 FROM [仕掛ロット]")
        else:
            conn.executemany(f"INSERT OR IGNORE INTO [{COURSE_UNKNOWN_TABLE}] (ロット番号)"
                             " VALUES (?)", [(lot,) for lot in lots])


def _same_file(a: Optional[Path], b: Optional[Path]) -> bool:
    if a is None or b is None:
        return False
    try:
        return Path(a).resolve() == Path(b).resolve()
    except OSError:
        return str(a) == str(b)


def import_lot_table(conn: sqlite3.Connection, table: str, path: Path,
                     second: Optional[Path] = None, *, result: ImportResult,
                     progress: Optional[Progress] = None,
                     progress_range: tuple[int, int] = (0, 100)) -> None:
    """仕掛台帳の1表を取り込む(`path` は1つ目 = 第1パスのファイル)。

    1つ目を読めたら手元を入れ替え、2つ目(第2パス)があれば**1つ目に無いロット・受注だけ**を足す。
    1つ目を**読めなかった・0行**のときは、**手元を入れ替えない**。2つ目は、1つ目が3回続けて読めなかった
    ときだけ、手元に無い分を足すのに使う(`first_unavailable`。VER4.9.9)。2つ目で手元をまるごと入れ替えることは
    しない(前は1つ目に「ファイルが無い」と2つ目で入れ替え、読めない・0行だとすぐ2つ目から足していた)。
    2つ目の SIKALOT は**圧縮版で列が違う**(設計_設備ｺｰｽ・実績_設備ｺｰｽ などが無い)ので、そこから
    足したロットは BOX かどうか決められず、`COURSE_UNKNOWN_TABLE` に控えて画面で断る。
    """
    from . import shell_events
    if shell_events.asking("業2"):
        _asked(conn, result, "import_lot", path, table=table, second=str(second) if second else "",
               progress=progress, range=list(progress_range))
        return
    spec = import_specs.LOT_IMPORT_SPECS[table]
    log.info("仕掛台帳 取り込み: %s → %s", path.name, table)
    mine = ImportResult()
    import_tables(
        conn, path, {table: spec},
        source_table=import_specs.LOT_SOURCE_TABLE,
        required=import_specs.REQUIRED_KEY_COLUMNS,
        blank_is_missing=import_specs.BLANK_IS_MISSING,
        fallbacks=import_specs.NULL_FALLBACKS,
        result=mine, progress=progress, progress_range=progress_range)
    if not mine.imported.get(table):
        # 1つ目が**読めなかった・0行**。手元は入れ替えない。3回続いたら手元に無い分だけ2つ目から足す(VER4.9.9)
        why = "ファイルを開けません" if table in mine.unreadable else "ファイルが0行です"
        first_unavailable(conn, table, second if second is not None and not _same_file(second, path) else None,
                          why, mine)
        result.merge(mine)
        return
    from . import lot_first_failures
    lot_first_failures.succeeded(conn, table)
    if table == "仕掛ロット":
        # 候補・コース不明の印は、**1つ目を読めて入れ替えたときだけ**作り直す(VER4.8.122。前は読む前に
        # 消していたので、読めなかった回に印だけ消えて、BOX か決められないロットを断れなくなった)
        with conn:
            conn.execute(f"DELETE FROM [{BOX_CHOICE_TABLE}]")
            conn.execute(f"DELETE FROM [{COURSE_UNKNOWN_TABLE}]")
        if _lacks_course(path):
            _mark_course_unknown(conn)            # 読んだ1つ目にも 設計_設備ｺｰｽ が無い
    if second is not None and not _same_file(second, path):
        # 1つ目に**無いロット・受注**だけを2つ目から足す(もともとの決まり。1つ目を正とする)
        merge_second_lot(conn, table, second, mine)
    result.merge(mine)


def first_unavailable(conn: sqlite3.Connection, table: str, second: Optional[Path], why: str,
                      result: ImportResult) -> None:
    """1つ目(第1パス)の表を読めなかった(フォルダに届かない・ファイルが無い・開けない・0行)。VER4.9.9

    **手元は入れ替えない。** 続けて読めなかった回数を数え(`lot_first_failures`。1分以上あけて1回)、
    `THRESHOLD`(3)回続いたときだけ、2つ目から**手元に無いロット・受注だけ**を足す。それまでは2つ目を使わない
    (現場の声:「すぐ第2パスに行くことは問題」。上流がファイルを置き換える数秒・一時のロックで2つ目へ行かない)。
    """
    from . import lot_first_failures as fails, shell_events
    if shell_events.asking("業2"):
        _asked(conn, result, "lot_unavailable", None, table=table, second=str(second) if second else "", why=why)
        return
    count, counted = fails.failed(conn, table, why)
    if second is not None and count >= fails.THRESHOLD:
        if not counted:
            return                       # 1分以内に続いた同じ失敗。2つ目はさっき見たばかり
        result.warnings.append(f"{table}: 第1パスが {count}回続けて読めていません({why})。手元は入れ替えず、"
                               f"手元に無い分だけ第2パス({second})から足しました")
        merge_second_lot(conn, table, second, result)
        return
    rest = max(fails.THRESHOLD - count, 0)
    result.warnings.append(f"{table}: 第1パスを読めません({why}。{count}回目)。手元はそのまま"
                           + (f"、第2パスはまだ使いません(あと{rest}回続いたら、手元に無い分だけ第2パスから足します)"
                              if second is not None else "(第2パスは設定されていません)"))


def merge_second_lot(conn: sqlite3.Connection, table: str, path: Path,
                     result: ImportResult) -> int:
    """2つ目の置き場所のファイルから、**1つ目に無いもの**だけを手元に足す。足した行数。

    1つ目にファイルはあるが、目当てのロット(受注)が入っていないとき、2つ目にあれば
    それを使う(現場の声)。同じロット・受注が両方にあれば1つ目を正とする
    (2つ目の行は足さない)。読めなければ一言残して何もしない(1つ目の分は入っている)。

    1つ目にロットはあるが BOX最終実績の寸法が空か BOX最終実績_設備名 が HOT のときは、2つ目の
    同じロットの行を**候補として控える**(`collect_box_choices`)。どれを使うかはロット情報の画面で選ぶ(勝手に埋めない)。
    """
    spec = import_specs.LOT_IMPORT_SPECS[table]
    key = LOT_MERGE_KEYS[table]
    try:
        rows = sync_sources.read_table(path, import_specs.LOT_SOURCE_TABLE)
    except SyncError as exc:
        result.unreadable.append(f"{table}(2つ目)")       # 読めなかった。覚えない(VER4.8.122)
        result.warnings.append(f"{table}: 2つ目の置き場所のファイルを読めませんでした({exc})")
        import_diag.write(f"  [{table}] 2つ目 {path} を読めません: {exc}")
        return 0
    fallbacks = import_specs.NULL_FALLBACKS
    have = {str(r[0]) for r in conn.execute(f"SELECT DISTINCT [{key}] FROM [{table}]")}
    columns = [c[0] for c in spec]
    col_list = ", ".join(f"[{c}]" for c in columns)
    marks = ", ".join("?" for _ in columns)
    added = 0
    keys: set[str] = set()
    try:
        with conn:
            for row in rows:
                values = {col: conv(row.get(src)) for col, src, conv in spec}
                value = values.get(key)
                if value is None or str(value).strip() == "" or str(value) in have:
                    continue
                cur = conn.execute(
                    f"INSERT OR IGNORE INTO [{table}] ({col_list}) VALUES ({marks})",
                    [values[col] if values[col] is not None else fallbacks.get(conv)
                     for col, _src, conv in spec])
                if cur.rowcount:
                    added += 1
                    keys.add(str(value))
    except sqlite3.Error as exc:
        log.exception("%s: 2つ目から足す途中でエラー", table)
        result.warnings.append(f"{table}: 2つ目の置き場所から足せませんでした({exc})")
        return 0
    if table == "仕掛ロット":
        if keys and rows and _course_source() not in rows[0]:
            _mark_course_unknown(conn, keys)      # 圧縮版から足したロットは BOX か決められない
        collect_box_choices(conn, rows, result)
    if added:
        result.imported[table] = result.imported.get(table, 0) + added
        what = "受注" if key == "受注番号" else "ロット"
        result.notes.append(f"{table}: 1つ目に無い{what} {len(keys):,}件"
                            f"({added:,}行)を2つ目の置き場所から足しました")
    import_diag.write(f"  [{table}] ← 2つ目 {Path(path).name}({path.parent}) "
                      f"1つ目に無い分 {added}行 を足した")
    log.info("%s: 2つ目(%s)から %s行 足しました", table, path, added)
    return added


def collect_box_choices(conn: sqlite3.Connection, rows: list, result: ImportResult) -> int:
    """BOX最終実績寸法が使えないロットについて、2つ目の SIKALOT の同じロットの行(BOX設計寸法)を候補に控える。

    控えた候補の数を返す。手元の `仕掛ロット`(1つ目 + 2つ目から足したロット)のうち、
    BOX最終実績_板厚・板幅・板丈 のどれかが 0、または BOX最終実績_設備名 が HOT の
    ロットだけが対象。同じ設備名・同じ寸法の行は1つにまとめる。
    **コイル形状(製造板丈 0)は板厚・板幅だけを見る**(丈 0 が正しい値。`lot_service.is_coil`)。
    """
    def missing(dims) -> str:
        return " OR ".join(f"COALESCE([BOX最終実績_{d}], 0) <= 0" for d in dims)
    coil = "(COALESCE([製造板丈], -1) = 0)"
    blank = (f"({coil} AND ({missing(lot_service.BOX_COIL_DIMENSIONS)}))"
             f" OR (NOT {coil} AND ({missing(lot_service.BOX_PLATE_DIMENSIONS)}))")
    unusable = ", ".join("?" for _ in lot_service.BOX_FINAL_UNUSABLE_EQUIPMENT)
    need = {str(r[0]) for r in conn.execute(
        f"SELECT DISTINCT [ロット番号] FROM [仕掛ロット] WHERE {blank}"
        f" OR UPPER(TRIM(COALESCE([BOX最終実績_設備名], ''))) IN ({unusable})",
        lot_service.BOX_FINAL_UNUSABLE_EQUIPMENT)}
    if not need:
        return 0
    lot_src = next(src for col, src, _conv in import_specs.LOT_IMPORT_SPECS["仕掛ロット"]
                   if col == "ロット番号")
    seen: set[tuple] = set()
    values: list[tuple] = []
    for row in rows:
        lot = import_specs.to_text(row.get(lot_src))
        if not lot or lot not in need:
            continue
        source = BOX_CHOICE_SOURCE
        dims = [import_specs.to_real(row.get(f"{source}_{d}")) or 0.0 for d in BOX_DIMENSIONS]
        # **どれか1つでも値があれば候補にする。** 参照パス2専用の SIKALOT には板丈が 0 の行も
        # ある(例: N7154X0 = 4.52 × 127.8 × 0)。0 は 0 のまま見せ、使えるか(資材展開に
        # 板幅・板丈が要る)は画面で分かるようにする
        if not any(v > 0 for v in dims):
            continue                      # この行には寸法が1つも無い
        equipment = import_specs.to_text(row.get("BOX設計_設備名")) or ""
        box_no = import_specs.to_text(row.get("BOX番号")) or ""
        key = (lot, equipment, *dims)
        if key in seen:
            continue
        seen.add(key)
        values.append((lot, box_no, equipment, *dims, source))
    if not values:
        return 0
    try:
        with conn:
            conn.executemany(
                f"INSERT INTO [{BOX_CHOICE_TABLE}] (ロット番号, BOX番号, BOX設計_設備名,"
                " 板厚, 板幅, 板丈, 出どころ) VALUES (?, ?, ?, ?, ?, ?, ?)", values)
    except sqlite3.Error as exc:
        log.exception("BOX最終実績の候補を控えられませんでした")
        result.warnings.append(f"仕掛ロット: 2つ目の BOX設計寸法の候補を控えられませんでした({exc})")
        return 0
    lots = len({v[0] for v in values})
    result.notes.append(f"仕掛ロット: BOX最終実績(板厚・板幅・板丈)が空か HOT のロット {lots:,}件に、"
                        f"2つ目の置き場所の BOX設計寸法 {len(values):,}件を候補として控えました"
                        "(ロット情報の画面で選べます)")
    import_diag.write(f"  [仕掛ロット] ← 2つ目 BOX最終実績が空か HOT のロット {lots}件 の候補 {len(values)}件")
    log.info("BOX最終実績が空か HOT のロット %s件 に2つ目の候補 %s件", lots, len(values))
    return len(values)


def _counts_text(path: Path) -> str:
    counts = source_db.table_counts(path)
    return ", ".join(f"{k} {v:,}" for k, v in counts.items()) or "(数えられません)"


def _with_diag(label: str, work: Callable[[], ImportResult]) -> ImportResult:
    """診断記録の見出しを付けて取り込む。いちばん外側なら記録の場所を知らせる。"""
    with import_diag.run(label) as outer:
        result = work()
        if outer:
            import_diag.write("  まとめ: " + result.summary().replace("\n", "\n    "))
            # ログフォルダは隠しフォルダの中なので、**画面から開ける道**を言う
            result.notes.append("取り込みの記録は、この下の「取り込みの記録」の「記録を見る」で"
                                f"開けます(ファイル: {import_diag.path_for()})")
    return result


def import_master(conn: sqlite3.Connection, source_path: Optional[Path] = None,
                  **kw: Any) -> ImportResult:
    """梱包資材マスタを取り込む(本体は `_import_master`。説明もそちら)。"""
    from . import work_status
    with work_status.work("マスタの取り込み"):
        result = _with_diag("マスタの取り込み",
                            lambda: _import_master(conn, source_path, **kw))
    # 取り込めないのが続いたら画面の記録に出す(VER4.8.120。`trouble`)
    from . import trouble
    errors = list(getattr(result, "errors", []) or [])
    if errors:
        trouble.failed(log, "マスタの取り込み", trouble.KIND_UNREADABLE,
                       "共有の梱包資材マスタの取り込み", " / ".join(errors[:3]))
    else:
        trouble.ok(log, "マスタの取り込み")
    if getattr(result, "imported", None):
        # 開いている画面へ「マスタが変わった」を知らせる(VER4.8.94)
        from . import master_state
        master_state.changed()
    return result


def import_lot_ledger(conn: sqlite3.Connection, directory: Optional[Path] = None,
                      **kw: Any) -> ImportResult:
    """仕掛台帳を取り込む(本体は `_import_lot_ledger`。説明もそちら)。"""
    return _with_diag("仕掛台帳の取り込み",
                      lambda: _import_lot_ledger(conn, directory, **kw))


def import_all(conn: sqlite3.Connection,
               *, progress: Optional[Progress] = None) -> ImportResult:
    """マスタと仕掛台帳をまとめて取り込む(画面の「取り込み」ボタン用)。

    片方が見つからなくてももう片方は取り込む。どちらが入って
    どちらが入らなかったかは結果のまとめに出る。
    """
    def work() -> ImportResult:
        # マスタは件数が多いので前半、仕掛台帳を後半に割り当てる
        result = import_master(conn, progress=progress, progress_range=(0, 50))
        result.merge(import_lot_ledger(conn, progress=progress,
                                       progress_range=(50, 100)))
        return result
    return _with_diag("まとめて取り込み", work)
