/*
  倉庫連携。

  現場は出す、倉庫は確認する。**どちらができるかはサーバが決める**
  (`can_confirm` / `can_cancel`)。画面がボタンの出し方を自分で決めると、
  現場の画面に確認ボタンが出る余地が生まれる。

  確認のエンドポイントは資材モードの権限がある端末にしか無いので、
  仮にここでボタンを描いても 404 になる ── 守りは1枚ではない。
*/

import { api, tokenUrl } from "../api.js";
import { confirmBox } from "../askbox.js";
import { openWindow } from "../desktop.js";
import * as draftStore from "../drafts.js";
import { store as clientStore } from "../store.js";
import * as nav from "../nav.js";
import { toast, toastError } from "../toast.js";
import * as tabs from "../tabs.js";
import * as lotPlan from "../lotplan_send.js";
import * as datasync from "../datasync.js";
import * as toggles from "../toggles.js";
// ロットの詳細はロット検索と同じものを出す(`../lotdetail.js`)。
// 動的に読むのは版クエリを合わせるため(`views/lot.js` と同じ理由)
const VERSION_QUERY = new URL(import.meta.url).search;
const lotdetail = await import(`../lotdetail.js${VERSION_QUERY}`);

const el = {};
let columns = [];
let isMaterial = false;
// 1行を開いたときの見せ方。**サーバが決める**(`ORDER_DETAIL`)
let detailFields = [];
let copyColumn = "発注コード";
// 押す前に見せる項目と言葉。**サーバが決める**(`ORDER_ASK*`)
let askFields = [];
let askTexts = {};

function setStatus(node, message, kind) {
  if (!message) { node.hidden = true; return; }
  node.hidden = false;
  node.textContent = message;
  node.className = `status status--${kind}`;
}

// ------------------------------------------------------------------
// 一覧
// ------------------------------------------------------------------
/** 倉庫へ送信できるか(作業長の端末だけ)。サーバが一覧と一緒に返す(`order_why`)。 */
function applyOrderWhy(why) {
  if (typeof why !== "string" || !el.send) return;
  el.send.disabled = Boolean(why);
  const note = document.getElementById("orderWhy");
  if (note) {
    note.hidden = !why;
    note.textContent = why;
  }
}

let draftsSig = null;          // 画面に出している下書きの「マスタから来た欄」(サーバの `drafts_sig`)

function render(view) {
  applyOrderWhy(view.order_why);
  // マスタが変わって下書きが作り直された(発注コード・単位・品名)。打ちかけは欄ごとに残る(`drafts.js`)
  if (typeof view.drafts_sig === "string") {
    if (draftsSig !== null && view.drafts_sig !== draftsSig && drafts.length) {
      draftsSig = view.drafts_sig;
      toast("マスタが変わったので、下書きを作り直しました。確かめてから送ってください", "warn");
      nav.go("/warehouse", false);
      return;
    }
    draftsSig = view.drafts_sig;
  }
  columns = view.columns;
  if (view.detail_fields) detailFields = view.detail_fields;
  if (view.copy_column) copyColumn = view.copy_column;
  if (view.ask_fields) askFields = view.ask_fields;
  if (view.ask) askTexts = view.ask;
  el.rows.replaceChildren(...view.rows.map(rowElement));
  el.listNote.textContent = view.message || "";
  el.listNote.hidden = !view.message;
  el.found.textContent = view.found ? `${view.found} 件` : "";
  el.pending.hidden = !view.pending;
  el.pending.textContent = `未確認 ${view.pending}`;
  if (el.unreadComments) {
    el.unreadComments.hidden = !view.unread_comments;
    el.unreadComments.textContent = `新しいコメント ${view.unread_comments}`;
    el.unreadComments.title = "相手が書いたコメントのうち、この端末でまだ開いていないもの";
  }
  if (el.readAllComments) el.readAllComments.hidden = !view.unread_comments;
  // 発注のタブ: 相手が書いた、まだ開いていないコメントがあれば光る
  setTabNews(el.ordersTabBadge, view.unread_comments ? `新${view.unread_comments}` : "");
  // 数字だけでは何の数か読めない(現場の声:「未確認 4とはなんだ」)。
  // 見えている一覧のうち、倉庫がまだ受けていない件数
  el.pending.title = isMaterial
    ? `倉庫がまだ確認していない発注が ${view.pending} 件あります`
    : `送った発注のうち、倉庫がまだ確認していないものが ${view.pending} 件`
      + "(この間は取り消せます)";
  // 一覧を出し直すときは切断依頼も(見張りの取り込みで届いた分を出す)
  loadCuts();
}

/* ================================================================
   切断依頼(`cut_requests`)。発注とは別の段。
   **できることはサーバが決める**(`can_cut` / `can_cancel`)
   ================================================================ */
async function loadCuts() {
  if (!el.cutRows) return;
  try {
    renderCuts(await api.get("/api/cut-requests"));
  } catch {
    // 一覧の本体(発注)は出ている。切断依頼が引けなくても赤い帯は出さない
  }
}

// ------------------------------------------------------------------
// タブの「まだ見ていないもの」(光る)
//
//   倉庫 … まだ開いていない切断依頼(サーバが数える `unread`)
//   現場 … 自分が送った依頼のうち、**状態が変わったのにまだ見ていない**もの
//          (受け取った・切った・取り消しが間に合わなかった)。どこまで見たかは
//          この端末の中だけの話なので、ブラウザに覚える(業務の事実ではない)
// ------------------------------------------------------------------
const CUT_SEEN_KEY = "warehouse:cutSeen";   // 手元の DB に覚える(`store.js`)
let lastCuts = null;

function readSeen() {
  try {
    const raw = clientStore.getItem(CUT_SEEN_KEY);
    return raw ? JSON.parse(raw) : null;
  } catch {
    return null;
  }
}

function writeSeen(map) {
  try {
    clientStore.setItem(CUT_SEEN_KEY, JSON.stringify(map));
  } catch {
    // 覚えられない環境(プライベートモード等)。光り方が少し変わるだけ
  }
}

function seenKey(item) {
  return `${item.state}${item.late ? "!" : ""}`;
}

/** 現場: いま見えている自分の依頼を「見た」にする。 */
function markCutsSeen() {
  if (!lastCuts || lastCuts.material) return;
  const seen = readSeen() || {};
  for (const item of lastCuts.items || []) if (item.mine) seen[item.id] = seenKey(item);
  writeSeen(seen);
}

function cutNews(body) {
  if (body.material) return body.unread || 0;
  const mine = (body.items || []).filter((item) => item.mine);
  const seen = readSeen();
  if (seen === null) {
    // 初めて開いた端末。これまでの分を「新しい」と光らせない
    writeSeen(Object.fromEntries(mine.map((item) => [item.id, seenKey(item)])));
    return 0;
  }
  return mine.filter((item) => (item.state === "受け取った" || item.state === "切った" || item.late)
                               && seen[item.id] !== seenKey(item)).length;
}

function cutsShown() {
  return el.listTabs && tabs.current(el.listTabs) === "cuts"
    && document.visibilityState === "visible";
}

/** タブの件数と光り。**色だけに頼らない**ので、件数の文字も出す。 */
function setTabNews(badge, text) {
  if (!badge) return;
  badge.textContent = text;
  badge.hidden = !text;
  const tab = badge.closest(".tab");
  if (tab) tab.dataset.glow = text ? "1" : "";
}

function updateCutTab() {
  if (!lastCuts) return;
  if (!lastCuts.material && cutsShown()) markCutsSeen();
  const n = cutNews(lastCuts);
  setTabNews(el.cutsTabBadge, n ? (lastCuts.material ? `新${n}` : `更新${n}`) : "");
  if (el.cutsTabBadge) {
    el.cutsTabBadge.title = lastCuts.material
      ? "まだ開いていない切断依頼の数"
      : "送った切断依頼のうち、受け取った・切ったに変わったのをまだ見ていないもの";
  }
}

function renderCuts(body) {
  lastCuts = body;
  updateCutTab();
  const items = body.items || [];
  el.cutRows.replaceChildren(...items.map(cutRow));
  el.cutEmpty.hidden = items.length > 0;
  el.cutUnread.hidden = !body.unread;
  el.cutUnread.textContent = body.material ? `新${body.unread}` : `倉庫未読 ${body.unread}`;
  el.cutUnread.title = body.material
    ? "まだ開いていない切断依頼の数"
    : "送った切断依頼のうち、倉庫がまだ開いていないもの(この間は取り消せます)";
}

function cutRow(item) {
  const tr = document.createElement("tr");
  tr.dataset.id = item.id;
  if (item.state === "取り消し" || item.replaced) tr.classList.add("is-cancelled");
  const td = (text, title = "") => {
    const cell = document.createElement("td");
    cell.textContent = text;
    if (title) cell.title = title;
    return cell;
  };
  const state = document.createElement("td");
  const mark = document.createElement("span");
  mark.className = `st st--${item.state_kind}`;
  mark.textContent = item.state_text;
  state.appendChild(mark);
  // この端末で送った・押したが、まだ共有(相手)へ届いていない
  if (item.unsent) {
    const wait = document.createElement("span");
    wait.className = "st st--warn unsent";
    wait.textContent = "未送信";
    wait.title = "共有フォルダに届かないため、まだ相手に届いていません。つながると自動で送ります";
    state.append(" ", wait);
  }
  if (item.replaced) {
    const note = document.createElement("div");
    note.className = "why";
    note.textContent = "送り直し済み(新しいほうを使います)";
    state.appendChild(note);
  }
  if (item.late) {
    const note = document.createElement("div");
    note.className = "why";
    note.textContent = item.late;
    state.appendChild(note);
  }
  const acts = document.createElement("td");
  const box = document.createElement("div");
  box.className = "rowacts";
  box.appendChild(button("開く", "btn--find", () => openCut(item)));
  if (item.can_cut) {
    box.appendChild(button("切った", "btn--commit", () => markCut(item, "cut")));
  }
  if (item.can_cancel) {
    box.appendChild(button("取り消し", "btn--danger", () => markCut(item, "cancel")));
  }
  acts.appendChild(box);
  tr.append(td(item.sent_short, item.sent_at), td(item.lot_no), td(item.summary),
            td(item.terminal), state, acts);
  return tr;
}

/** 紙面を別の窓で開く(印刷はその窓の「印刷する」)。倉庫が開くと「受け取った」になる。 */
function openCut(item) {
  if (!openWindow(tokenUrl(`/report/cut-sent/${encodeURIComponent(item.id)}`),
                  `切断依頼 ${item.lot_no}`)) {
    toast("別の窓を開けませんでした。ポップアップの許可を確認してください。", "warn");
    return;
  }
  // 倉庫が開いたら状態が変わる。少し待ってから出し直す
  window.setTimeout(loadCuts, 800);
}

async function markCut(item, action) {
  const ask = action === "cut"
    ? `Lot ${item.lot_no} の切断依頼を「切った」にします。よろしいですか？`
    : `Lot ${item.lot_no} の切断依頼を取り消します。倉庫の一覧では「取り消し」と出ます。よろしいですか？`;
  if (!(await confirmBox(ask, { ok: action === "cut" ? "切った" : "取り消す",
                               danger: action !== "cut" }))) return;
  try {
    const body = await api.post(`/api/cut-requests/${action}`, { id: item.id });
    renderCuts(body);
    toast(body.message, "ok");
  } catch (err) {
    // 断られても一覧は返る(相手が先に動かした結果も見える)
    if (err.body && err.body.items) renderCuts(err.body);
    toastError(err);
  }
}

/**
 * 1つの升。**主を太く、従を小さく**の2行に組む。
 *
 * どれを主に、どれを従に置くかは**サーバの指図**(`ORDER_VIEW`)で、
 * ここは言われたとおりに `row.values` から拾って並べるだけ。
 * 事実の置き場所は `values` ただ1つ。
 */
function cell(row, column) {
  const td = document.createElement("td");
  if (column.numeric) td.className = "n";

  if (column.kind === "status") {
    const chip = document.createElement("span");
    // 種別名はサーバが返す(`presenters/warehouse.py`)。
    // 共通の状態ピルへ写すだけで、良し悪しの判断はしない
    chip.className = `st st--${row.status_kind}`;
    chip.textContent = row.status;
    td.appendChild(chip);
    // この端末で登録したが、まだ共有(倉庫)へ届いていない。つながれば自動で送る
    if (row.unsent) {
      const wait = document.createElement("span");
      wait.className = "st st--warn unsent";
      wait.textContent = "未送信";
      wait.title = "共有フォルダに届かないため、まだ倉庫に届いていません。つながると自動で送ります";
      td.append(" ", wait);
    }
    return td;
  }

  const head = document.createElement("span");
  head.className = "pri";
  const value = row.values[column.primary];
  head.textContent = (value === "" || value === null) ? "---" : value;
  // 省略されたときに全文を出す。畳んだせいで読めなくなるのを防ぐ
  head.title = head.textContent;
  td.appendChild(head);

  const sub = (column.sub || [])
    .map((label) => row.values[label])
    .filter((v) => v !== "" && v !== null && v !== undefined)
    .join(column.sep || " ");
  if (sub) {
    const tail = document.createElement("span");
    tail.className = "sec";
    tail.textContent = sub;
    tail.title = sub;
    td.appendChild(tail);
  }
  return td;
}

function rowElement(row) {
  const tr = document.createElement("tr");
  for (const column of columns) tr.appendChild(cell(row, column));
  tr.appendChild(actionsCell(row));
  // **行を押したら開く。** 一覧は詰めて並べるので字が小さく、
  // 「どの発注だったか」を確かめるには開く場所が要る。
  // ボタンを押したときは開かない(操作と閲覧を混ぜない)
  tr.tabIndex = 0;
  tr.addEventListener("click", (event) => {
    if (event.target.closest("button, a")) return;
    openOrder(row);
  });
  tr.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" && event.key !== " ") return;
    event.preventDefault();
    openOrder(row);
  });
  return tr;
}

/**
 * 1行を大きく出す(VBA `frmWarehouseOrder.lstOrders_Click`)。
 *
 * VBAは同じフォームの中に13個のラベルを並べて埋めていた。こちらは
 * 一覧が14列の表で、同じ場所に置くと表が読めなくなるので開いて出す。
 *
 * **発注コードは押したときだけ控える**(VBA `evtHatchu_Click`)。
 * あちらは青字・下線・枠付きのラベルに「クリックでコピー」と出して
 * いた。開いただけで控えると、利用者が別に写していたものを黙って
 * 消すことになる。
 */
function openOrder(row, { focus = false } = {}) {
  el.orderTitle.textContent = row.values[copyColumn] || `管理番号 ${row.mgr_no}`;
  el.orderStatus.textContent = row.status;
  el.orderStatus.className = `st st--${row.status_kind}`;
  el.orderFields.replaceChildren(
    ...detailFields.map((f) => detailRow(row, f)));
  // 前の行で出した「コピーしました」を持ち越さない(VBA も選択のたびに
  // `lblCopyMsg` を空にしていた)
  el.orderCopied.textContent = "";
  openedRow = row;
  // 打ちかけのコメントは**その発注ごと**に置く。前の発注に打ちかけた文を
  // 次の発注へ持ち越さない(以前は欄に残ったまま、別の発注に書けた)
  el.commentText.value = "";
  draftStore.bind(el.commentText, `warehouse.comment.${row.mgr_no}`, "コメント");
  el.commentList.replaceChildren();
  el.commentEmpty.hidden = true;
  el.orderModal.showModal();
  loadComments(row, focus);
}

/* ================================================================
   やり取り(コメント)

   **書けるかどうか・理由はサーバが決める**(`write_why`)。開いたら
   この端末では既読になる(サーバ側)ので、閉じたら一覧を取り直して
   「新」の印を消す。
   ================================================================ */
let openedRow = null;

async function loadComments(row, focus) {
  try {
    const body = await api.get(`/api/warehouse/comments?mgr_no=${row.mgr_no}`);
    renderComments(body);
    if (focus && !el.commentText.disabled) el.commentText.focus();
  } catch (err) {
    toastError(err);
  }
}

function renderComments(body) {
  const items = (body.comments || []).map((c) => {
    const li = document.createElement("li");
    if (c.mine) li.classList.add("mine");
    // 書いた側で地の色を分ける(現場・倉庫)
    li.dataset.side = c.side_key || "field";
    if (c.unread) li.classList.add("unread");
    const meta = document.createElement("div");
    meta.className = "comments__meta";
    meta.textContent = `${c.side} ${c.terminal} ・ ${c.written_at}`
      + (c.unread ? " ・ 新" : "");
    const text = document.createElement("div");
    text.className = "comments__text";
    text.textContent = c.text;
    li.append(meta, text);
    // 自分のコメント: 相手が見たか(文はサーバが決める)
    if (c.mine && c.seen) {
      const seen = document.createElement("div");
      seen.className = "comments__seen";
      seen.dataset.seen = c.seen_by && c.seen_by.length ? "yes" : "no";
      seen.textContent = (c.seen_by && c.seen_by.length ? "✔ " : "… ") + c.seen;
      li.append(seen);
    }
    return li;
  });
  el.commentList.replaceChildren(...items);
  el.commentEmpty.hidden = items.length > 0;
  if (items.length) items[items.length - 1].scrollIntoView({ block: "nearest" });
  const why = body.write_why || "";
  el.commentText.disabled = Boolean(why);
  el.commentSend.disabled = Boolean(why);
  el.commentWrite.hidden = Boolean(why);
  el.commentWhy.hidden = !why;
  el.commentWhy.textContent = why;
}

async function sendComment() {
  if (!openedRow) return;
  const text = el.commentText.value.trim();
  if (!text) { el.commentText.focus(); return; }
  try {
    const body = await api.post("/api/warehouse/comment",
                                { mgr_no: openedRow.mgr_no, text });
    el.commentText.value = "";
    draftStore.done(el.commentText);
    renderComments(body);
    toast(body.message || "コメントを書きました。", "ok");
    // **一覧もすぐ出し直す**(コメントの件数・「未読」を、窓の後ろの一覧に)。
    // 手元を引くだけなので、窓は開いたまま書き続けられる
    load();
  } catch (err) {
    // 断られても一覧は返る(書けない理由と、いまのやり取り)
    if (err.body && err.body.comments) renderComments(err.body);
    toastError(err);
  }
}

function detailRow(row, field) {
  const box = document.createElement("div");
  if (field.big) box.className = "big";
  const dt = document.createElement("dt");
  dt.textContent = field.label;
  const dd = document.createElement("dd");
  const value = row.values[field.key];
  const text = (value === "" || value === null || value === undefined)
    ? "---" : String(value);
  dd.textContent = text;

  if (field.key === copyColumn && text !== "---") {
    // **押せることが見て分かる形にする**(VBA は青字・下線・枠付き)
    dd.className = "copyable";
    dd.tabIndex = 0;
    dd.role = "button";
    // 札(CSS の ::after)で出す。ブラウザの title の吹き出しは押しても文が変わらない
    dd.dataset.tip = COPY_TIP;
    dd.setAttribute("aria-label", `${text}(クリックでコピー)`);
    const copy = () => copyCode(text, dd);
    dd.addEventListener("click", copy);
    dd.addEventListener("keydown", (event) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      event.preventDefault();
      copy();
    });
  }
  box.append(dt, dd);
  return box;
}

const COPY_TIP = "クリックでコピー";
const COPIED_MS = 1500;
let copiedTimer = 0;

/** 発注コードを控える。**控えられたかどうかは必ず言う** ── 押したその場所で。 */
async function copyCode(text, dd) {
  window.clearTimeout(copiedTimer);
  let ok = true;
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    ok = false;
  }
  // 押した所の札を「コピーしました」に変える(少ししたら元の案内に戻す)
  if (dd) {
    dd.dataset.tip = ok ? "コピーしました" : "コピーできませんでした";
    dd.classList.toggle("copied", ok);
    dd.classList.toggle("copyfail", !ok);
    copiedTimer = window.setTimeout(() => {
      dd.dataset.tip = COPY_TIP;
      dd.classList.remove("copied", "copyfail");
    }, COPIED_MS);
  }
  if (ok) {
    el.orderCopied.textContent = "コピーしました";
    el.orderCopied.className = "why ok";
  } else {
    // 権限やブラウザの都合で控えられないことがある。**黙らない**
    el.orderCopied.textContent =
      "コピーできませんでした。値を選んで写してください。";
    el.orderCopied.className = "why";
  }
}

function actionsCell(row) {
  const td = document.createElement("td");
  const box = document.createElement("div");
  box.className = "rowacts";

  // **どのLotの発注かを辿れるようにする。**
  //
  // 現場は ロット情報 → 資材選択 → 送信 の順に進む。受け取る側から
  // その逆(発注に付いているLotを開いて同じように展開する)ができないと、
  // 何のための発注なのかを確かめる手立てが、番号を目で読んで別の端末で
  // 引き直すしかない(現場の指摘:「倉庫モードの時に送られてきた
  // データに添付しているLOT情報を現場モードのように展開できる必要が
  // あります」)。7桁を打ち直させない ── 打ち間違えても開けてしまう
  if (row.lot_no) {
    // **画面は移らない。** ここで出して、閉じれば一覧のまま。
    // 以前はロット検索へ飛ばしていたが、確かめるだけなのに戻るには
    // たどり直しで、現場から「非常に手間」と言われた
    box.appendChild(button("Lotを開く", "btn--find",
                           () => peekLot(row.lot_no)));
  }

  // やり取り。**あるときだけ**件数と、未読があれば「新」を出す。押すと
  // 発注を開いてやり取りの欄へ。まだ無い発注は、行を開けば書く欄がある
  // (全部の行に出すと、130行の一覧でボタンが3つずつ並んで読めなくなる)
  if (row.comments) {
    const label = `コメント ${row.comments}`;
    const b = button(label, "btn--find", () => openOrder(row, { focus: true }));
    if (row.unread) {
      const mark = document.createElement("span");
      mark.className = "newmark";
      mark.textContent = `新${row.unread}`;
      b.appendChild(mark);
    }
    if (row.unseen_mine) {
      // 自分が書いたのに、相手がまだ見ていない。**誰が読んでいないのかを書く**
      // (「相手未読」では分かりにくかった。現場の声)
      const wait = document.createElement("span");
      wait.className = "waitmark";
      wait.textContent = `${row.partner}が未読${row.unseen_mine}`;
      wait.title = `あなたが書いたコメントのうち、${row.partner}がまだ開いていないもの。`
        + `${row.partner}が開くと「既読」に変わります(返事を書く必要はありません)`;
      b.appendChild(wait);
    } else if (row.seen_mine) {
      // 書いたものは全部、相手が見た
      const done = document.createElement("span");
      done.className = "seenmark";
      done.textContent = "✔既読";
      done.title = `あなたが書いたコメントを、${row.partner}が開いて見ました`;
      b.appendChild(done);
    }
    if (row.latest_comment) b.title = `最新: ${row.latest_comment}`;
    box.appendChild(b);
  }

  // できることはサーバが返す。ここで条件を組み立て直さない
  if (row.can_confirm) {
    box.appendChild(button("確認済みにする", "btn--commit", async () => {
      if (await ask("confirm", row)) act("/api/warehouse/confirm", row);
    }));
  }
  if (row.can_cancel) {
    box.appendChild(button("取り消し", "btn--danger", async () => {
      if (await ask("cancel", row)) act("/api/warehouse/cancel", row);
    }));
  }
  // 倉庫の「確認を外す」(確認済みの行)。現場の取り消しとは別の操作
  if (row.can_unconfirm) {
    box.appendChild(button("確認を外す", "btn--find", async () => {
      if (await ask("unconfirm", row)) act("/api/warehouse/unconfirm", row);
    }));
  }
  // Lotを開くだけなら「操作」ではないので、理由の文は出したままにする。
  // **操作のボタン(確認・取り消し・確認を外す)だけを見る。** ボタンなら何でも数えて
  // いたので、Lotの入った発注では理由が一度も出ていなかった
  if (!row.can_confirm && !row.can_cancel && !row.can_unconfirm) {
    const why = document.createElement("span");
    why.className = "why";
    why.style.margin = "0";
    // 「できない」ことを空欄で示さない。なぜ押せないのかを書く。
    // **言葉はサーバが決める**(送った端末で絞るなど、条件はサーバが持つ)
    if (row.why) {
      why.textContent = row.why;
    } else if (row.status === "確認済み") {
      why.textContent = isMaterial ? "確認済みです"
        : "倉庫が確認済みのため取り消せません";
    } else if (row.status === "取消済") {
      why.textContent = "取り消し済みです";
    } else {
      // 未確認なのにボタンが無い場合。資材モードは確認できるはずなので
      // ここへは来ないが、来たときに空欄にはしない
      why.textContent = "この画面からできる操作はありません";
    }
    box.appendChild(why);
  }

  td.appendChild(box);
  return td;
}

function button(label, kind, onClick) {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = `btn ${kind}`;
  btn.textContent = label;
  btn.addEventListener("click", onClick);
  return btn;
}

// ------------------------------------------------------------------
// 通信
// ------------------------------------------------------------------
function params() {
  const period = toggles.value(el.periodGroup, "period") || "all";
  const params = new URLSearchParams({ q: el.q.value.trim(), period });
  if (el.cancelled && el.cancelled.checked) params.set("cancelled", "1");
  return params;
}

function query() {
  return `/api/warehouse/orders?${params()}`;
}

async function load() {
  try {
    render(await api.get(query()));
  } catch (err) {
    toastError(err);
  }
}

// **取り込み元まで見に行く更新。** 手元のDBを引き直すだけでは、ツールを
// 開きっぱなしにした端末に新しい発注が出てこない ── 現場が昼に出した
// ぶんは、閉じて開き直すまで一覧に現れなかった。
//
//     押されたとき … 必ず見に行く。変わっていなければそう言う
//     見張りのとき … 取り込み元の姿だけ見て、変わっていたら取り込む
//
async function pull({ quiet = false } = {}) {
  const search = params();
  if (quiet) search.set("only_if_changed", "1");
  try {
    const body = await api.post(`/api/warehouse/refresh?${search}`, {});
    // **共有が見えないことを、見張りでも黙らない。** 以前は見張りが失敗を
    // 飲み込んだので、共有が見えない間も一覧は「最新」に見えていた(通し点検)
    showReach(body.refresh);
    // 見張りのときは、変わっていないのに画面を作り直さない ── 選んで
    // いる行や途中の操作を、何も起きていないのに取り上げることになる
    if (!quiet || body.refresh.updated) render(body);
    // 切断依頼は**別の窓**(資材選択のプレビュー)から送る。共有が変わらない限り
    // 出し直さなかったので、共有が見えない間に送った依頼が、送った端末の一覧にも
    // 出なかった(通し点検)。手元から引くだけなので、見張りのたびに引き直す
    else loadCuts();
    if (!quiet) toast(body.refresh.message, body.refresh.looked ? "ok" : "ng");
    else if (body.refresh.updated) toast(body.refresh.message, "ok");
  } catch (err) {
    // 見張りは黙って諦める。共有へ届かない端末で、一定の間隔で
    // 赤い帯が出続けるのは邪魔でしかない(次の回でまた試す)
    if (!quiet) toastError(err);
  }
}

/** 共有フォルダが見えているか。見えなければ、一覧の上に**消えない**一言を出す。 */
function showReach(refresh) {
  if (!el.reach) return;
  if (!refresh) return;
  const lost = refresh.looked === false;
  // 見に行けたが、一部の表を取り込めなかった(送れていない分があって見送った等)。
  // 変わっていなかった回(`updated` も `errors` も無い)は前の表示のまま
  const partial = !lost && (refresh.errors || []).length > 0;
  if (!lost && !partial && !refresh.updated && refresh.looked) {
    if (el.reach.dataset.kind === "lost") { el.reach.hidden = true; el.reach.dataset.kind = ""; }
    return;
  }
  el.reach.hidden = !(lost || partial);
  el.reach.dataset.kind = lost ? "lost" : partial ? "partial" : "";
  el.reach.textContent = lost
    ? `⚠ 共有フォルダが見えません。この一覧は最後に取り込んだ時点のものです(${refresh.message})`
    : partial
      ? `⚠ 共有の最新を一部取り込めていません: ${refresh.errors.join(" / ")}`
      : "";
}

/** そのLotの詳細をこの場で出す。**作業中のロットは変えない。** */
async function peekLot(lotNo) {
  try {
    const body = await api.get(
      `/api/lot/${encodeURIComponent(lotNo)}/peek`);
    lotdetail.show(body, { peek: true });
    if (!body.found) toast(body.message || "そのロットは見つかりません", "ng");
  } catch (err) {
    toastError(err);
  }
}

/**
 * 押す前に訊く(VBA `btnConfirm_Click` / `btnDelete_Click`)。
 *
 * **何を動かすのかを見せてから訊く。** 確認も取り消しも取り返しが
 * つかず、一覧は14列を詰めて並べるので、押す行を1行ずれて選んでも
 * 気づけない。VBAはどちらの操作でも 品名・発注コード・登録日時 を
 * 出して Yes/No を訊いていた。
 */
function ask(kind, row) {
  const text = askTexts[kind] || {};
  return askWith({
    title: text.title, why: text.why, ok: text.ok,
    fields: askFields.map((label) => ({ label, value: row.values[label] })),
  });
}

/**
 * 訊く窓そのもの。題・理由・押す言葉・見せる項目は**呼ぶ側(サーバ)が決める**
 * (同じロットの確認は `/api/warehouse/send` が `ask` で中身を返す)。
 */
function askWith(spec) {
  return new Promise((resolve) => {
    el.askTitle.textContent = spec.title || "よろしいですか？";
    // 警告として先に読ませたい文(`lead`)は上に。項目の説明(`why`)は下に
    if (el.askLead) {
      el.askLead.hidden = !spec.lead;
      el.askLead.textContent = spec.lead || "";
    }
    el.askWhy.textContent = spec.why || "";
    el.askYes.textContent = spec.ok || "する";
    el.askFields.replaceChildren(...(spec.fields || []).map((item) => {
      const box = document.createElement("div");
      // 1件を大きく見せる窓(確認・取り消し)と、何件かを並べる窓(二重送信)がある
      box.className = spec.compact ? "" : "big";
      const dt = document.createElement("dt");
      dt.textContent = item.label;
      const dd = document.createElement("dd");
      const value = item.value;
      dd.textContent = (value === "" || value === null || value === undefined)
        ? "---" : value;
      box.append(dt, dd);
      return box;
    }));

    const done = (yes) => {
      el.askYes.removeEventListener("click", onYes);
      el.askNo.removeEventListener("click", onNo);
      el.askModal.removeEventListener("close", onNo);
      el.askModal.close();
      resolve(yes);
    };
    const onYes = () => done(true);
    const onNo = () => done(false);
    el.askYes.addEventListener("click", onYes);
    el.askNo.addEventListener("click", onNo);
    // Esc や枠の外で閉じたときも「やめる」
    el.askModal.addEventListener("close", onNo);
    el.askModal.showModal();
  });
}

async function act(path, row) {
  try {
    const body = await api.post(path, { mgr_no: row.mgr_no });
    toast(body.message, "ok");
  } catch (err) {
    // 409 は「他の端末が先に動かした」。古い一覧のまま押させない
    toastError(err);
  }
  await load();
}

async function send(confirmDuplicate = false) {
  keepDraftQty();
  const values = {};
  for (const [key, node] of Object.entries(el.fields)) values[key] = node.value.trim();
  // EX受注かどうかは**打った内容から推し量らない**。組み立てた側
  // (資材選択)が立てた旗をそのまま運ぶ(`presenters/outputs.build_orders`)
  values.is_ex_order = draftIsEx;
  // 下書きかどうかも運ぶ。サーバはこれを見て**LotNoが作業中のロットと
  // 同じか**を確かめる ── 画面で打てなくするだけにしない(守りは1枚では
  // ない)。手入力は別のロットの分を起こすことがあるので掛からない
  values.from_draft = drafts.length > 0;
  // **下書きが2行以上なら全行を一緒に送る**(1P0113 の角材と松板)。サーバは
  // 全行を1回で登録し、1行でもだめなら1行も登録しない ── 片方だけが倉庫に
  // 届くと、倉庫は半分だけ用意してしまう
  if (drafts.length > 1) values.rows = drafts.map((d) => ({ ...d }));
  // 一緒に送るオーダー(チェックしたもの)。サーバが確かめて発注の行に入れる
  if (drafts.length && drafts[0].orders) values.orders = pickedOrders();
  // 「在庫分を引く」で引いた台数。サーバが送る直前の在庫で確かめ直す
  if (stockUsed) values.use_stock = stockUsed;
  // 倉庫へのひとこと。**発注の欄ではない**ので、下書きでも打てる
  if (el.sendComment) values.comment = el.sendComment.value.trim();
  if (confirmDuplicate) values.confirm_duplicate = true;

  try {
    const body = await api.post("/api/warehouse/send", values);
    // 共有に届かず、手元に預かっただけのとき(`queued`)は「送れた」と言わない
    setStatus(el.sendStatus, body.message, body.queued ? "warn" : "ok");
    toast(body.message, body.queued ? "ng" : "ok");
    // 送った内容は消す。同じものを二度送らせないため
    for (const node of Object.values(el.fields)) node.value = "";
    if (el.sendComment) el.sendComment.value = "";
    if (el.sameLotWarn) el.sameLotWarn.hidden = true;
    draftStore.done(el.sendComment, ...Object.values(el.fields));
    stock = null;
    stockUsed = 0;
    if (values.rows) { drafts = []; showDraft(); } else dropDraft();
    await load();
  } catch (err) {
    // マスタが変わって下書きを作り直した(発注コード・単位が変わった)。画面を読み直して確かめさせる
    if (err.code === "draft_changed") {
      toast(err.message, "warn");
      nav.go("/warehouse", false);
      return;
    }
    // 送る直前に在庫が減っていた(ほかの端末が先に使った・払い出した)。
    // 発注数を引く前に戻し、いまの在庫で出し直す
    if (err.code === "stock_changed" && err.body) {
      if (el.fields.hatchu_suu && err.body.before !== undefined) {
        el.fields.hatchu_suu.value = String(err.body.before);
        keepDraftQty();
      }
      stock = err.body.stock || null;
      stockUsed = 0;
      stockSkipped = false;
      showStock();
      setStatus(el.sendStatus, err.message, "ng");
      return;
    }
    // 同じロットで、もう発注している。**何を送ってあるかを見せてから**続けるかを訊く。
    // 警告であって止めない(追加の注文もある)
    if (err.code === "already_sent" && err.body && err.body.ask && !confirmDuplicate) {
      checkSameLot(0);
      if (await askWith(err.body.ask)) return send(true);
      setStatus(el.sendStatus, "送信をやめました。", "warn");
      return;
    }
    setStatus(el.sendStatus, err.message, "ng");
    // まとめて送った何行目で断られたか。その行を出してから欄を指す
    const row = err.body && err.body.error ? err.body.error.row : undefined;
    if (values.rows && Number.isInteger(row)) { draftAt = row; showDraft(); }
    if (err.field && el.fields[err.field]) el.fields[err.field].focus();
  }
}

/** 期間を決めてCSVに出す(集計 / 発注データ)。 */
async function exportCsv(button) {
  const status = document.getElementById("exportStatus");
  const start = document.getElementById("exportStart");
  const end = document.getElementById("exportEnd");
  button.disabled = true;
  try {
    const body = await api.post("/api/warehouse/export", {
      kind: button.dataset.export, start: start.value, end: end.value,
    });
    setStatus(status, body.message, "ok");
    toast("CSVを書き出しました", "ok");
  } catch (err) {
    setStatus(status, err.message, "ng");
    if (err.field === "start") start.focus();
    if (err.field === "end") end.focus();
  } finally {
    button.disabled = false;
  }
}

/** 下書きで打ち直した発注数を、その下書きに書き戻す(行を移る前・送る前)。 */
function keepDraftQty() {
  if (!drafts.length || !el.fields.hatchu_suu) return;
  drafts[draftAt].hatchu_suu = el.fields.hatchu_suu.value.trim();
}

/* ================================================================
   資材選択から届いた下書き

   **まだ登録していない。** 1件ずつ欄に入れて、内容を確かめてから
   「倉庫へ送信」を押してもらう(1P0113 は角材と松板の2行になる)。
   発注は取り消しに人手が要るので、送る前に画面で見せる。
   ================================================================ */
let drafts = [];
let draftAt = 0;
/** いま欄に入っているのがEX受注の行か(送信時に運ぶ)。 */
let draftIsEx = false;
/** EX受注で空のまま送る欄。サーバが持っている(`ex_blank_keys`)。 */
let exBlankKeys = [];

/**
 * EX受注の欄を**押せなくする**(VBA `BuildRowUI` の `Enabled=False` 相当)。
 *
 * 空で送るのが正しいので、打てるままにしておくと「入れ忘れ」に見える。
 * 押せない形にして、理由を添える ── 押せないことだけ示して黙ると、
 * 壊れているのか決まりなのかが分からない(§2.3)。
 */
function applyExLock(on) {
  draftIsEx = Boolean(on);
  for (const key of exBlankKeys) {
    const node = el.fields[key];
    if (!node) continue;
    // 見た目は `.input:disabled`(沈んだ地・not-allowed)が持っている
    node.disabled = draftIsEx;
    if (draftIsEx) node.value = "";
    // **押せない欄に「必須」の印を残さない。** 空で送るのが正しいので、
    // * が付いたままだと入れろと言っていることになる
    const mark = document.querySelector(`label[data-for="${key}"] .req`);
    if (mark) mark.hidden = draftIsEx;
  }
  if (el.exNote) el.exNote.hidden = !draftIsEx;
}

/**
 * 下書きを出しているあいだ、**発注数以外を打ち直せなくする**
 * (VBA `BuildRowUI`。原文は発注数だけが入力欄で、ほかはラベルだった)。
 *
 * **送るのは道具が組み立てたもの、人が触るのは発注数だけ。** 資材選択が
 * ロットから引いた値を打ち直せると、LotNo を書き替えて別のロットの発注に
 * してしまえる ── そうなると倉庫が受け取った現物と帳簿が合わなくなり、
 * どちらが正しいのかを後から決められない。
 *
 * `disabled` ではなく `readOnly` にするのは、**読めて選べるまま**に
 * するため。原文もラベルで出していた(発注コードを控えることがある)。
 *
 * 打ち直したいときは「入力を消す」で下書きから抜け、手入力に切り替わる。
 */
function applyDraftLock(on) {
  for (const [key, node] of Object.entries(el.fields)) {
    node.readOnly = on && key !== "hatchu_suu";
  }
  if (el.draftNote) el.draftNote.hidden = !on;
}

/* ================================================================
   在庫を充てる(`presenters/warehouse.stock_view`)

   下書きのパレットと同じ幅×丈の在庫があれば聞く。**押すまでは何も変えない。**
   「在庫分を引く」で発注数を減らし、「倉庫へ送信」で決まる(置き場に「持出」の印)。
   ================================================================ */
/** いまの下書きで使える在庫(サーバが組み立てたもの)。無ければ null。 */
let stock = null;
/** 「在庫分を引く」で引いた台数。送信で運ぶ。 */
let stockUsed = 0;
/** 引く前の発注数(「やめる」で戻す)。 */
let stockBefore = "";
/** 「引かない」を押した。 */
let stockSkipped = false;

function showStock() {
  const box = el.stockOffer;
  if (!box) return;
  const on = drafts.length === 1 && Boolean(stock);
  box.hidden = !on;
  if (!on) return;
  let ask = stock.ask;
  let change = stock.change || stock.why || "";
  if (stockUsed) {
    ask = stock.used_text;
    change = stock.change;
  } else if (stockSkipped) {
    ask = `在庫は使いません(使える在庫 ${stock.total}台)。`;
    change = "";
  }
  el.stockAsk.textContent = ask;
  el.stockChange.textContent = change;
  el.stockChange.hidden = !change;
  el.stockUse.hidden = Boolean(stockUsed);
  el.stockSkip.hidden = Boolean(stockUsed) || stockSkipped;
  el.stockUndo.hidden = !stockUsed;
}

/** 「在庫分を引く」。いまの発注数で、何台をどこから使うかをサーバに決めてもらう。 */
async function useStock() {
  const qty = el.fields.hatchu_suu ? el.fields.hatchu_suu.value.trim() : "";
  try {
    const body = await api.post("/api/warehouse/stock/plan", { qty });
    stock = body.stock || null;
    if (!stock) {
      setStatus(el.sendStatus, body.message, "warn");
    } else if (!stock.use) {
      setStatus(el.sendStatus, stock.why, "warn");
      if (el.fields.hatchu_suu) el.fields.hatchu_suu.focus();
    } else {
      stockBefore = qty;
      stockUsed = stock.use;
      stockSkipped = false;
      el.fields.hatchu_suu.value = String(stock.after);
      keepDraftQty();
      setStatus(el.sendStatus, "", "ok");
    }
  } catch (err) {
    toastError(err);
  }
  showStock();
}

/** 「やめる」。発注数を引く前に戻す。 */
function undoStock() {
  if (stockUsed && el.fields.hatchu_suu) {
    el.fields.hatchu_suu.value = stockBefore;
    keepDraftQty();
  }
  stockUsed = 0;
  stockSkipped = false;
  showStock();
}

/* ================================================================
   一緒に送るオーダー(`presenters/warehouse.orders_block`)

   同じロットでもオーダーごとに資材が違うことがある。同じ資材で一緒に送るオーダーに
   チェックを付け、発注数はその梱包数の合計にする(手で直すこともできる)。
   納入先のオーダー(ロット検索で選んだもの)は外せない。
   ================================================================ */
function pickedOrders() {
  // 画面の欄ではなく下書きの値から読む(2行目を出しているあいだは欄が隠れている)
  const block = drafts.length ? drafts[0].orders : null;
  if (!block) return [];
  return block.items.filter((item) => item.checked || item.picked).map((item) => item.order_no);
}

function showOrders() {
  const box = document.getElementById("orderPick");
  if (!box) return;
  // オーダーの選び方は1行目(パレット。EXの台と枚なら台)に付いてくる。1行目を出しているときだけ見せる
  const block = drafts.length && draftAt === 0 ? drafts[0].orders : null;
  box.hidden = !block;
  if (!block) return;
  document.getElementById("orderPickLead").textContent = block.lead;
  const why = document.getElementById("orderPickWhy");
  why.hidden = !block.reason;
  why.textContent = block.reason || "";
  const list = document.getElementById("orderPickList");
  list.replaceChildren(...block.items.map((item) => {
    const li = document.createElement("li");
    const label = document.createElement("label");
    const check = document.createElement("input");
    check.type = "checkbox";
    check.dataset.order = item.order_no;
    check.dataset.packages = item.packages === null ? "" : String(item.packages);
    check.checked = item.checked || item.picked;
    // 納入先のオーダーは外せない(外すと納入先が決まらない)
    check.disabled = item.picked;
    check.addEventListener("change", ordersChanged);
    label.append(check, document.createTextNode(item.label));
    li.appendChild(label);
    return li;
  }));
}

/** チェックを変えた。発注数をチェックしたオーダーの梱包数の合計に直す(分からなければ触らない)。 */
function ordersChanged() {
  const boxes = [...document.querySelectorAll("#orderPickList input[data-order]")].filter((b) => b.checked);
  if (!el.fields.hatchu_suu || boxes.some((b) => b.dataset.packages === "")) return;
  // 在庫を引いていたら、元の数が変わるので引く前に戻す(引き直すかはもう一度押して決める)
  if (stockUsed) undoStock();
  const total = boxes.reduce((sum, b) => sum + Number(b.dataset.packages), 0);
  el.fields.hatchu_suu.value = total > 0 ? String(total) : "";
  keepDraftQty();
  for (const item of drafts[0].orders.items) {
    item.checked = boxes.some((b) => b.dataset.order === item.order_no);
  }
}

function showDraft() {
  showStock();
  showOrders();
  // 右の一覧の上の「資材選択から N 件 届いています。」も合わせる(送る・入力を消すで消える)
  if (el.draftsArrived) {
    el.draftsArrived.hidden = !drafts.length;
    if (el.draftsCount) el.draftsCount.textContent = `${drafts.length} 件`;
  }
  const box = el.drafts;
  if (!box) return;
  box.hidden = !drafts.length;
  const notice = drafts.length ? (drafts[0].notice || "") : "";
  if (el.draftNotice) {
    el.draftNotice.hidden = !notice;
    el.draftNotice.textContent = notice;
  }
  if (!drafts.length) { applyExLock(false); applyDraftLock(false); return; }

  draftAt = Math.max(0, Math.min(draftAt, drafts.length - 1));
  const order = drafts[draftAt];
  for (const [key, node] of Object.entries(el.fields)) {
    node.value = order[key] === undefined || order[key] === null ? "" : String(order[key]);
  }
  applyExLock(order.is_ex_order);
  // ロット検索なしの下書きは、品名・発注コード・単位のほかを自分で打つ(どの欄も打ち直せる)
  applyDraftLock(!order.no_lot);
  el.draftPos.textContent = `${draftAt + 1} / ${drafts.length}`;
  el.draftPrev.disabled = draftAt === 0;
  el.draftNext.disabled = draftAt === drafts.length - 1;
  checkSameLot(0);
  lotPlan.reload();
}

// ------------------------------------------------------------------
// 同じロットで、もう発注しているか(送る前の一言)
// ------------------------------------------------------------------
let sameLotTimer = 0;
let sameLotAsked = "";

/**
 * LotNo が入ったら、同じロットの発注(取り消していないもの・ほかの端末の分も)を数えて欄の下に出す。
 * **警告であって止めない** ── 追加の注文もある(現場の声)。送るときにも一覧を見せて訊く。
 */
function checkSameLot(delay = 400) {
  if (!el.sameLotWarn || !el.fields.lot_no) return;
  window.clearTimeout(sameLotTimer);
  sameLotTimer = window.setTimeout(async () => {
    const lot = el.fields.lot_no.value.trim();
    sameLotAsked = lot;
    if (!lot) { el.sameLotWarn.hidden = true; return; }
    try {
      const body = await api.get(`/api/warehouse/same-lot?lot_no=${encodeURIComponent(lot)}`);
      // 待つ間に打ち変えていたら古い答えは出さない
      if (sameLotAsked !== lot || el.fields.lot_no.value.trim() !== lot) return;
      el.sameLotWarn.hidden = !body.message;
      el.sameLotWarn.textContent = body.message || "";
    } catch (err) {
      // 数えられなくても送れる(送るときにもう一度確かめる)
      el.sameLotWarn.hidden = true;
    }
  }, delay);
}

/** 送れたぶんは下書きから外す。同じものを二度送らせない。 */
function dropDraft() {
  if (!drafts.length) return;
  drafts.splice(draftAt, 1);
  showDraft();
}

// ------------------------------------------------------------------
export function start(state, material, lotPeekWhy) {
  isMaterial = material;
  drafts = [];          // 再入場のたびに真っさらから(`nav.js`)
  draftAt = 0;
  stock = null;
  stockUsed = 0;
  stockBefore = "";
  stockSkipped = false;
  exBlankKeys = state.ex_blank_keys || [];
  draftIsEx = false;
  for (const id of ["reach", "rows", "listNote", "found", "pending", "unreadComments", "readAllComments", "q", "refresh",
                    "sendComment",
                    "send", "clearForm", "sendStatus", "cancelled", "exNote", "sameLotWarn",
                    "drafts", "draftPrev", "draftNext", "draftPos", "draftNote",
                    "draftsArrived", "draftsCount",
                    "draftNotice", "cutRows", "cutEmpty", "cutUnread",
                    "stockOffer", "stockAsk", "stockChange", "stockUse", "stockSkip", "stockUndo",
                    "listTabs", "ordersTabBadge", "cutsTabBadge"]) {
    el[id] = document.getElementById(id);
  }
  // 発注フォームは現場モードにしか無い
  el.fields = {};
  for (const node of document.querySelectorAll('[id^="f-"]')) {
    el.fields[node.id.slice(2)] = node;
  }
  if (el.fields.lot_no) el.fields.lot_no.addEventListener("input", () => checkSameLot());
  // 作業予定ライン(新規発注の下)。新規発注のロットについて出す
  lotPlan.startLotPlanCard(el.fields.lot_no || null);

  // **絞り込みの道具は取りに行く前に揃える。** `query()` が期間の
  // セグメントを見るので、`load()` より後に拾うと1回目が投げる
  el.periodGroup = document.querySelector('.seg[aria-label="期間"]');

  // 一覧の面(発注 | 切断依頼)。切断依頼の面を開いたら、現場は「見た」にして光りを消す
  if (el.listTabs) {
    tabs.attach(el.listTabs);
    const changed = () => window.setTimeout(updateCutTab, 0);
    el.listTabs.addEventListener("click", changed);
    el.listTabs.addEventListener("keydown", changed);
    document.addEventListener("visibilitychange", changed);
    nav.onLeave(() => document.removeEventListener("visibilitychange", changed));
  }

  render(state);
  load();
  // マスタが変わったら(アクセス権限を直した等)、倉庫へ送信できるか・作業予定ラインを引き直す
  datasync.onChange(() => {
    load();
    lotPlan.reload();
  });

  el.refresh.addEventListener("click", () => pull());
  // 新しいコメントをまとめて既読に(現場の声:「取り込んだものを全部見るのは厳しい」)。
  // **この端末の「新」の印を消すだけ**で、相手には「見た」と伝えない(実際には読んでいないので)
  if (el.readAllComments) {
    el.readAllComments.addEventListener("click", async () => {
      const ok = await confirmBox(
        "新しいコメントを全部、この端末で既読にします(いま一覧に出ていない発注の分も含みます)。\n"
        + "相手には「見た」と伝えません。中身を読みたいものがあれば、先に開いてください。",
        { ok: "まとめて既読にする" });
      if (!ok) return;
      try {
        const body = await api.post("/api/warehouse/comments/read-all", {});
        toast(body.message, "ok");
        load();
      } catch (err) {
        toastError(err);
      }
    });
  }
  // **開いたらすぐ一度見に行く。** 見張りの最初の回は 15 秒後なので、それまでは
  // 開く前に手元へ取り込んだ分しか出ず、送ったばかりの発注が最大 15 秒見えなかった
  // (通し点検: 倉庫が開いてから 14.6 秒後に出た)。変わっていなければ何もしない
  pull({ quiet: true });
  startWatch();
  // ロットの詳細を使えるようにする。**資材展開は渡さない** ── ここは
  // 確かめる場所なので、ボタンはテンプレートにも出していない
  for (const id of ["orderModal", "orderTitle", "orderStatus",
                    "orderFields", "orderClose", "orderCopied",
                    "commentList", "commentEmpty", "commentWrite", "commentText",
                    "commentSend", "commentWhy",
                    "askModal", "askTitle", "askFields", "askWhy", "askLead",
                    "askYes", "askNo"]) {
    el[id] = document.getElementById(id);
  }
  el.orderClose.addEventListener("click", () => el.orderModal.close());
  el.commentSend.addEventListener("click", sendComment);
  el.commentText.addEventListener("keydown", (event) => {
    // Ctrl+Enter で書く(Enter だけは改行)
    if (event.key === "Enter" && event.ctrlKey) { event.preventDefault(); sendComment(); }
  });
  // 閉じたら一覧を取り直す。開いたコメントは既読になったので「新」を消す。
  // **いつも取り直す**(手元を引くだけで軽い)── 以前は「新」があった行だけで、
  // 書いたあと・相手の「見ました」が届いたあとは、並び替えるか画面を移るまで古いままだった
  el.orderModal.addEventListener("close", () => {
    openedRow = null;
    load();
  });
  el.orderModal.addEventListener("click", (event) => {
    if (event.target === el.orderModal) el.orderModal.close();
  });

  lotdetail.mount({ expandAbsentWhy: lotPeekWhy });
  nav.onLeave(lotdetail.stop);
  // **打つそばから絞る。** Enterを押すまで何も起きない作りだったので、
  // 現場からは「絞り込みが効かない」に見えていた ── 打った本人には
  // 押し忘れたのか効かないのか区別できない。連打で毎回サーバへ
  // 聞きにいかないよう少しだけ間を置く(資材選択の一覧と同じ)
  let typing = 0;
  el.q.addEventListener("input", () => {
    window.clearTimeout(typing);
    typing = window.setTimeout(load, 250);
  });
  el.q.addEventListener("keydown", (event) => {
    // 待たずにいま出す
    if (event.key === "Enter") {
      event.preventDefault();
      window.clearTimeout(typing);
      load();
    }
  });
  toggles.attach(el.periodGroup, "period", load);
  if (el.cancelled) el.cancelled.addEventListener("change", load);

  // 期間を決めてCSVに出す。**ブラウザには渡さない**(設定タブの出力先へ書く)。書いた場所を出す
  for (const button of document.querySelectorAll("[data-export]")) {
    button.addEventListener("click", () => exportCsv(button));
  }
  if (el.send) el.send.addEventListener("click", () => send());
  if (el.clearForm) {
    el.clearForm.addEventListener("click", () => {
      // 下書きは送るまでサーバが預かっている。捨てたことを伝えないと、
      // 開き直したときにまた出てくる
      if (drafts.length) api.post("/api/warehouse/drafts/discard", {}).catch(toastError);
      // **下書きから抜ける。** 消したのに下書きの錠が残っていると、
      // 空欄なのに打てない状態になる。ここが手入力への切り替え口でも
      // ある(道具が組み立てた値を直したいときは、一度消して打ち直す)
      drafts = [];
      draftAt = 0;
      stock = null;
      stockUsed = 0;
      // 先に錠を外す。外さないと、EXの下書きを消したあとも
      // 発注コード欄が押せないまま残る
      applyExLock(false);
      applyDraftLock(false);
      showDraft();
      for (const node of Object.values(el.fields)) node.value = "";
      draftStore.done(...Object.values(el.fields));
      setStatus(el.sendStatus, "", "ok");
      checkSameLot(0);
    });
  }

  // 資材選択から届いた下書き。サーバがテンプレートに埋めてある
  if (el.drafts) {
    try {
      drafts = JSON.parse(el.drafts.dataset.orders || "[]");
    } catch {
      drafts = [];
    }
    // 在庫の案内は1行の下書きだけ(1P0113 の2行には出さない)
    stock = drafts.length === 1 ? (drafts[0].stock || null) : null;
    if (el.stockUse) {
      el.stockUse.addEventListener("click", useStock);
      el.stockSkip.addEventListener("click", () => { stockSkipped = true; showStock(); });
      el.stockUndo.addEventListener("click", undoStock);
    }
    el.draftPrev.addEventListener("click", () => { keepDraftQty(); draftAt -= 1; showDraft(); });
    el.draftNext.addEventListener("click", () => { keepDraftQty(); draftAt += 1; showDraft(); });
    showDraft();
  }
  keepTyping();
}

/**
 * 送る前の打ちかけを、止まっても失わない(`drafts.js`)。倉庫へのひとことはいつも。
 * 発注の欄は**手で打つとき**だけ ── 資材選択から届いた下書きはサーバが預かって
 * いて、開き直せばまた出る(打ちかけを重ねると、下書きと食い違う)。
 */
function keepTyping() {
  if (el.sendComment) draftStore.bind(el.sendComment, "warehouse.send.comment", "倉庫へのひとこと");
  if (drafts.length) return;
  for (const [key, node] of Object.entries(el.fields)) {
    draftStore.bind(node, `warehouse.send.${key}`, "発注の欄");
  }
  // 打ちかけの LotNo が戻ったときも数える
  checkSameLot(0);
}

// ------------------------------------------------------------------
// 見張り
// ------------------------------------------------------------------
// 一定の間隔で取り込み元の姿だけを見に行き、変わっていたら取り込む。
// **見に行くだけなら共有への往復は軽い**(ファイルの大きさと更新時刻を
// 見るだけで、開きも読みもしない)。
//
// 間隔は「気づくのが遅れて困る長さ」で決める。発注は出してすぐ動く
// ものではないので、分の単位で足りる。短くしても共有を叩く回数が
// 増えるだけで、現場の仕事は速くならない。
//
// コメントはやり取りなので、発注より早く届けたい(現場の声:「書いたらすぐ一覧で
// 付けたこと・付いたことが分かるようにしてほしい」)。見に行くのはファイルの姿だけ
// なので、短くしても共有の負担はほとんど増えない。
const WATCH_MS = 15_000;

let watch = 0;

function startWatch() {
  window.clearInterval(watch);
  watch = window.setInterval(() => {
    // 発注の窓を開いている間は取り込まない。取り込みは総入れ替えで、開いている行の
    // 番号が付け直されることがある(閉じたら一覧を取り直し、次の回で取り込む)
    if (el.orderModal && el.orderModal.open) return;
    pull({ quiet: true });
  }, WATCH_MS);
  // 画面を出たら止める。**出たあとも見に行き続けない** ── 見えていない
  // 画面のために共有を叩くのは、誰の役にも立たない
  nav.onLeave(() => window.clearInterval(watch));
}
