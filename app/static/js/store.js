/*
  store.js — 画面の覚え(この PC の手元の DB。`packaging_tool/client_store.py`)

  前は localStorage に置いていた値(打ちかけ・切断依頼の既読・メモの最後のシートと印刷の設定・予定ロット欄の畳み)。
  ブラウザ版のアドレス(ポート)が毎回変わるようになると localStorage は起動のたびに空になるので、手元の DB へ移す。

  - 口は localStorage と同じ(getItem / setItem / removeItem)。使う側はほぼ変えない
  - 読むのは画面が開いたときに受け取った値(`window.APP.store`)。同期で読める
  - 書くと、すぐ手元の DB へ送る(続けて書いたものは少しまとめる。閉じる瞬間は sendBeacon)。
    **localStorage にも今までどおり書く**(前の版へ戻したときも読めるように)
  - 移し(案B): localStorage にあって手元の DB に無いキーは、開いたときに送る(手元の DB にあるものは上書きしない)
*/
import { tokenUrl } from "./api.js";

const PREFIXES = ["pt.draft.", "warehouse:cutSeen", "memo.lastSheet", "memo.print", "lotPlans.folded"];
const cache = { ...((window.APP && window.APP.store) || {}) };
let sets = {};
let dels = new Set();
let timer = 0;

const ours = (key) => typeof key === "string" && PREFIXES.some((p) => key.startsWith(p));

function local() {
  try { return window.localStorage; } catch { return null; }
}

function body() {
  const out = JSON.stringify({ set: sets, delete: [...dels] });
  sets = {};
  dels = new Set();
  return out;
}

function flush() {
  window.clearTimeout(timer);
  timer = 0;
  if (!Object.keys(sets).length && !dels.size) return;
  const payload = body();
  fetch(tokenUrl("/api/client-store"), { method: "POST", body: payload, headers: { "Content-Type": "application/json" } })
    .catch(() => { /* 送れなくても localStorage には残る */ });
}

function later() {
  if (!timer) timer = window.setTimeout(flush, 300);
}

window.addEventListener("pagehide", () => {
  if (!Object.keys(sets).length && !dels.size) return;
  window.clearTimeout(timer);
  try {
    navigator.sendBeacon(tokenUrl("/api/client-store"), new Blob([body()], { type: "application/json" }));
  } catch { /* */ }
});

export const store = {
  getItem(key) {
    if (Object.prototype.hasOwnProperty.call(cache, key)) return cache[key];
    const ls = local();
    try { return ls ? ls.getItem(key) : null; } catch { return null; }
  },
  setItem(key, value) {
    const text = String(value);
    cache[key] = text;
    try { local()?.setItem(key, text); } catch { /* 満杯・使えない */ }
    if (ours(key)) { sets[key] = text; dels.delete(key); later(); }
  },
  removeItem(key) {
    delete cache[key];
    try { local()?.removeItem(key); } catch { /* */ }
    if (ours(key)) { delete sets[key]; dels.add(key); later(); }
  },
};

// 移し(案B): localStorage にだけあるものを手元の DB へ(手元にあるものは上書きしない)
(function migrate() {
  const ls = local();
  if (!ls) return;
  const items = {};
  try {
    for (let i = 0; i < ls.length; i += 1) {
      const key = ls.key(i);
      if (ours(key) && !Object.prototype.hasOwnProperty.call(cache, key)) items[key] = ls.getItem(key);
    }
  } catch { return; }
  if (!Object.keys(items).length) return;
  Object.assign(cache, items);
  fetch(tokenUrl("/api/client-store"), {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ set: items, only_missing: true }),
  }).catch(() => {});
})();
