// 前の版(Python で動く版)が残したデータを、Python なしの版がそのまま引き継ぐか
//   node tests/windows/carry.mjs --exe <exe> --home <tools/carry_data.py が作ったフォルダ>
import { DatabaseSync } from "node:sqlite";
import { readFileSync, existsSync } from "node:fs";
import { join } from "node:path";
import { args, check, finish, cleanEnv, startBrowser, run, ask, sleep, within, noPython, chromium } from "./lib.mjs";

const { exe, home } = args();
const want = JSON.parse(readFileSync(join(home, "expected.json"), "utf8"));
const local = join(home, "local");
const env = cleanEnv({ PACKAGING_TOOL_LOCAL_DIR: local });
const db = join(local, "data", "packaging_tool.db");
const share = join(home, "share", "梱包資材マスタ.sqlite3");
// 起動・送信で変わってよい表: 取り込みの記録・読めなかった回数・送った記録・動いている印・画面の覚え(時刻)
const MOVING = /^(sync_|_|outbox|取り込み|書き戻し)|記録$|状態管理$|^仕掛台帳_1つ目の失敗$/;

function query(path, sql, ...p) {
  const conn = new DatabaseSync(path, { readOnly: true });
  conn.exec("PRAGMA busy_timeout = 20000");
  try { return conn.prepare(sql).all(...p); } finally { conn.close(); }
}
/** 画面の中の JSON は \\uXXXX で書いてある */
const shown = (t) => t.replace(/\\u([0-9a-f]{4})/gi, (_, h) => String.fromCharCode(parseInt(h, 16)));
const plain = (v) => (v instanceof Uint8Array ? Buffer.from(v).toString("hex") : v);

console.log(`前の版 VER${want.version} のデータを開きます`);
const app = await startBrowser(exe, env);
check(app.ready.version !== want.version, `動いているのは新しい版(${app.ready.version})`);
noPython(app.proc.pid, "起動");

// ---- まだ送れていなかった発注とコメントが、共有へ1回だけ届く
let sent = [];
for (let i = 0; i < 120 && !sent.length; i += 1) {
  await ask(app.url, "GET", "/api/health?beat=1");
  sent = query(share, "SELECT * FROM 資材パレット注文管理 WHERE LotNo = 'K2'");
  if (!sent.length) await sleep(1000);
}
check(sent.length === 1, `送れていなかった発注が共有に届いた(${sent.length} 件)`);
await sleep(4000);
await ask(app.url, "GET", "/api/health?beat=1");
await sleep(4000);
check(query(share, "SELECT 1 FROM 資材パレット注文管理 WHERE LotNo = 'K2'").length === 1, "2回は届かない");
check(query(share, "SELECT 1 FROM 資材パレット注文管理 WHERE LotNo = 'K1'").length === 1, "先に届いていた発注は1件のまま");
check(query(share, "SELECT 1 FROM 発注コメント WHERE 本文 = 'まだ届いていない発注'").length === 1, "その発注のコメントも届いた");

// ---- 手元の表: 前の版の行が1つも欠けない(列が増えるのはよい)
let rows = 0;
for (const [name, t] of Object.entries(want.local)) {
  if (MOVING.test(name)) { console.log(`  比べない: ${name}(${t.rows.length} 行)`); continue; }
  let now;
  try { now = query(db, `SELECT * FROM "${name}"`); } catch (e) { check(false, `${name} が無い: ${e.message}`); continue; }
  // 取り込み直すと振り直される番号(主キー)と、送り終えると変わる印(手元 → 取込・共有の番号)は比べない。空は NULL も "" も同じ
  const skip = new Set(["管理番号", "ID", "更新日時", ...(name === "資材パレット注文管理" || name === "発注コメント" ? ["作成元", "取込元管理番号"] : [])]);
  const cols = t.columns.map((c, i) => [c, i]).filter(([c]) => !skip.has(c));
  const have = now.map((r) => JSON.stringify(cols.map(([c]) => plain(r[c]) ?? "")));
  const lost = t.rows.map((r) => JSON.stringify(cols.map(([, i]) => r[i] ?? ""))).filter((r) => { const i = have.indexOf(r); if (i < 0) return true; have.splice(i, 1); return false; });
  rows += t.rows.length;
  if (lost.length) check(false, `${name}: 前の版の ${t.rows.length} 行のうち ${lost.length} 行が無い ${lost[0].slice(0, 300)} いま: ${(now[0] && JSON.stringify(now.map((r) => cols.map(([c]) => plain(r[c]) ?? ""))) || "").slice(0, 600)}`);
}
check(rows > 0, `手元の表の行を比べた(${rows} 行)`);

// ---- 設定・配置図・メモの控え
const config = JSON.parse(readFileSync(join(local, "data", "user_config.json"), "utf8").replace(/^\uFEFF/, ""));
for (const [k, v] of Object.entries(want.config)) check(JSON.stringify(config[k]) === JSON.stringify(v), `設定 ${k} はそのまま`);
for (const [name, text] of Object.entries(want.files)) {
  const path = join(local, name);
  check(existsSync(path) && readFileSync(path, "utf8").replaceAll("\r\n", "\n") === text, `${name} はそのまま`);
}

// ---- 画面に出る
const memo = (await ask(app.url, "GET", `/api/memo/sheets/${want.sheet}`)).json;
const cells = JSON.stringify((memo.sheet || memo).cells);
check(cells.includes("前の版で書いた字") && cells.includes("①㈱髙"), "メモの字が出る");
check(shown((await ask(app.url, "GET", "/inventory")).text).includes("引き継ぎの棚"), "保管位置マップに前の版で足した棚が出る");
await ask(app.url, "POST", "/api/mode", { mode: "material" });
const orders = (await ask(app.url, "GET", "/warehouse")).text;
check(orders.includes("K1") && orders.includes("K2"), "倉庫連携に前の版の発注が出る");
const browser = await chromium();
const page = await browser.newPage();
await page.goto(app.url + "memo", { waitUntil: "domcontentloaded" });
await page.waitForSelector("dialog[open]", { timeout: 60_000 });
check((await page.locator("dialog[open]").innerText()).includes("保存できなかった変更が残っています"), "届かなかったメモの変更を、戻すか訊く");
await page.locator("dialog[open] button", { hasText: "戻して保存する" }).click();
await page.waitForTimeout(2500);
check(JSON.stringify((await ask(app.url, "GET", `/api/memo/sheets/${want.sheet}`)).json).includes("届かなかった字"), "戻して保存すると字が入る");
await browser.close();

check(run(exe, ["--stop", "--force"], env).code === 0, "止めた");
check((await within(app.ended, 60_000)) === 0, "exe が終わった");
finish();
