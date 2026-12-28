/*
  予定ロットの「確認済み」を畳む(VER4.8.91)── `lotplans_view.js` を Node で動かす。

  現場の声:「確認済みは畳んで、押したときだけ出すようにしてください」
  見ること: 未確認だけが上の一覧に出る / 確認済みは「確認済み N件」を押したときだけ出る /
  見張りで出し直しても開け閉めが変わらない / 確認済みが0件ならボタンは出ない。
*/
import { mkdtempSync, copyFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const work = mkdtempSync(join(tmpdir(), "lotplans_"));
copyFileSync(join(ROOT, "app", "static", "js", "lotplans_view.js"), join(work, "lotplans_view.js"));
copyFileSync(join(ROOT, "app", "static", "js", "datasync.js"), join(work, "datasync.js"));
// 見に行った回数を数える(マスタが変わったら見に行き直すか)
writeFileSync(join(work, "api.js"), `
export const api = { get(path) { globalThis.gets.push(path); return new Promise(() => {}); },
                     post() { return new Promise(() => {}); } };`);
writeFileSync(join(work, "nav.js"), "export function onLeave() {}\nexport function planBadge() {}");
writeFileSync(join(work, "toast.js"), "export function toast() {}\nexport function toastError() {}");
// 画面の覚え(VER4.9.10 から localStorage ではなく store.js)。中身は localStorage と同じ口
writeFileSync(join(work, "store.js"), `
// 本物と同じく localStorage にも書く(試験はそちらを見る)
const ls = () => globalThis.window.localStorage;
export const store = { getItem(k) { return ls().getItem(k); }, setItem(k, v) { ls().setItem(k, v); },
                       removeItem(k) { delete ls().store[k]; } };`);

function makeEl() {
  const handlers = {};
  const attrs = {};
  return {
    hidden: false, textContent: "", className: "", title: "", type: "", dataset: {}, children: [],
    handlers, attrs,
    addEventListener(type, fn) { handlers[type] = fn; },
    click() { if (handlers.click) handlers.click(); },
    replaceChildren(...nodes) { this.children = nodes; },
    append(...nodes) { this.children.push(...nodes); },
    setAttribute(k, v) { attrs[k] = v; },
    querySelector() { return null; },
    querySelectorAll() { return []; },
  };
}
const els = {};
globalThis.document = {
  getElementById(id) { return (els[id] ||= makeEl()); },
  createElement() { return makeEl(); },
  querySelector() { return null; },
};
globalThis.gets = [];
// Node の BroadcastChannel は開いたままだと終わらないので、ここでは使わない(見張りの道だけ試す)
delete globalThis.BroadcastChannel;
const listeners = {};
globalThis.window = {
  setInterval() { return 1; }, clearInterval() {},
  APP: { dataEpoch: 3 },
  addEventListener(type, fn) { (listeners[type] ||= []).push(fn); },
  removeEventListener() {},
  dispatchEvent(event) { (listeners[event.type] || []).forEach((fn) => fn(event)); return true; },
  // 欄ごと畳んだかを覚える場所(VER4.8.148)
  localStorage: { store: {}, getItem(k) { return this.store[k] ?? null; }, setItem(k, v) { this.store[k] = String(v); } },
};
globalThis.CustomEvent = class { constructor(type, init) { this.type = type; this.detail = init?.detail; } };

const mod = await import(pathToFileURL(join(work, "lotplans_view.js")).href);
const item = (id, seen) => ({ plan_id: id, lot_no: id, line: "AIM", seen, opened: seen,
                              sent_label: "10/23 09:15", terminal: "PC", summary: "" });
const lots = (node) => node.children.map((li) => li.dataset.plan);
let failed = 0;
function check(what, got, want) {
  const ok = JSON.stringify(got) === JSON.stringify(want);
  if (!ok) { failed += 1; console.log(`NG ${what}: ${JSON.stringify(got)} != ${JSON.stringify(want)}`); }
}

const state = { lines: ["AIM"], label: "この端末のライン: AIM", days: 7, why: "",
                items: [item("N1", false), item("S1", true), item("S2", true)] };
mod.startPlans(state, async () => {});

check("未確認だけ上に", lots(els.planList), ["N1"]);
check("確認済みは畳んである", els.planSeenList.hidden, true);
check("畳んだ一覧は空", lots(els.planSeenList), []);
check("ボタンは出る", els.planFold.hidden, false);
check("件数", els.planFold.textContent.startsWith("確認済み 2件"), true);

els.planFold.click();
check("押すと出る", els.planSeenList.hidden, false);
check("確認済みの中身", lots(els.planSeenList), ["S1", "S2"]);
check("aria", els.planFold.attrs["aria-expanded"], "true");

mod.render({ ...state, items: [item("N1", false), item("S1", true), item("S2", true), item("S3", true)] });
check("見張りで出し直しても開いたまま", els.planSeenList.hidden, false);
check("増えた分も出る", lots(els.planSeenList), ["S1", "S2", "S3"]);

els.planFold.click();
check("もう一度押すと畳む", els.planSeenList.hidden, true);

mod.render({ ...state, items: [item("S1", true)] });
check("未確認0件なら上の一覧は隠す", els.planList.hidden, true);
check("新しいものは無いと言う", [els.planEmpty.hidden, els.planEmpty.textContent],
      [false, "新しい予定ロットはありません"]);

mod.render({ ...state, items: [item("N2", false)] });
check("確認済み0件ならボタンは出さない", els.planFold.hidden, true);

// マスタが変わったら(VER4.8.94)、この端末の立場をすぐ見に行き直す。同じ世代なら行かない
const { announce } = await import(pathToFileURL(join(work, "datasync.js")).href);
const before = globalThis.gets.length;
announce(3);
check("同じ世代なら見に行かない", globalThis.gets.length, before);
announce(4);
check("世代が変わったら見に行く", globalThis.gets.slice(before), ["/api/lot/plans?refresh=1"]);

// 欄ごと畳む(VER4.8.148。現場の声「予定ロットを確認しないと高さがかさんで仕掛一覧が見れなくなる」)
check("最初は開いている", els.planBody.hidden, false);
els.planToggle.click();
check("畳むと中身を隠す", [els.planBody.hidden, els.planToggle.textContent], [true, "▾ 開く"]);
check("この端末に覚える", window.localStorage.store["lotPlans.folded"], "1");
mod.render({ ...state, items: [item("N9", false)] });
check("見張りで出し直しても畳んだまま", els.planBody.hidden, true);
check("畳んでも未確認の件数は見出しに出る", [els.planUnseen.hidden, els.planUnseen.textContent], [false, "未確認 1件"]);
els.planToggle.click();
check("開く", [els.planBody.hidden, window.localStorage.store["lotPlans.folded"]], [false, "0"]);

if (failed) { console.log(`${failed} 件 NG`); process.exit(1); }
console.log("OK");
