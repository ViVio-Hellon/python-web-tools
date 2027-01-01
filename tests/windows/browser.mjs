// ブラウザ版(同じ exe の --browser)の画面を、本物のブラウザで押して確かめる
//   node tests/windows/browser.mjs --exe <exe>
import { args, check, finish, cleanEnv, freshLocal, startBrowser, run, ask, within, noPython, chromium } from "./lib.mjs";

const { exe } = args();
const env = cleanEnv({ PACKAGING_TOOL_LOCAL_DIR: freshLocal("browser") });
const app = await startBrowser(exe, env);
check(/^http:\/\/127\.0\.0\.1:\d+\/$/.test(app.url), `ready の URL に合言葉が載らない: ${app.url}`);
const browser = await chromium();
const page = await browser.newPage();
const errors = [];
page.on("pageerror", (e) => errors.push(String(e)));
await page.goto(app.url, { waitUntil: "domcontentloaded" });
await page.waitForSelector("nav a, .rail a", { timeout: 120_000 });

async function rail(mode) {
  const links = await page.$$eval("nav a[href^='/'], .rail a[href^='/']", (els) => [...new Set(els.map((e) => e.getAttribute("href")))]);
  check(links.length >= 3, `${mode}: レールのボタン ${links.length} 個`);
  for (const href of links) {
    const began = Date.now();
    await page.locator(`a[href='${href}']`).first().click();
    await page.waitForURL((u) => u.href.includes(href), { waitUntil: "domcontentloaded", timeout: 30_000 }).catch(() => {});
    const took = ((Date.now() - began) / 1000).toFixed(1);
    await page.waitForTimeout(1200);
    check(page.url().includes(href) && (await page.locator("main, .page, body").first().innerText()).length > 20, `${mode}: 押して開く ${href}(${took}秒)いま ${page.url()}`);
  }
}
await rail("はじめのモード");
// 画面を全部(レールに出ないものも)直に開く
for (const mode of ["field", "material"]) {
  await ask(app.url, "POST", "/api/mode", { mode });
  for (const path of ["/", "/lot", "/selection", "/layout", "/inventory", "/warehouse", "/memo", "/pallet-fit", "/settings", "/log", "/manual", "/memo/print"]) {
    const r = await page.goto(app.url + path.slice(1), { waitUntil: "load" });
    check(r.status() < 400, `${mode}: ${path} → ${r.status()}`);
    await page.waitForTimeout(300);
  }
}
// 打って保存できる(メモ)
await page.goto(app.url + "memo", { waitUntil: "domcontentloaded" });
await page.waitForSelector("#mView");
await page.waitForTimeout(1500);
await page.locator("#mView").click({ position: { x: 20, y: 10 } });
await page.keyboard.type("画面から打った字");
await page.keyboard.press("Enter");
let saved = "";
for (let i = 0; i < 20 && !saved.includes("画面から打った字"); i += 1) {
  await page.waitForTimeout(500);
  const list = (await ask(app.url, "GET", "/api/memo/sheets")).json;
  saved = JSON.stringify((await ask(app.url, "GET", `/api/memo/sheets/${list.sheets[0].id}`)).json);
}
check(saved.includes("画面から打った字"), "メモに打った字が保存される");
noPython(app.proc.pid, "画面を一通り開いたあと");
check(!errors.length, `画面のエラーなし ${errors.slice(0, 3)}`);
const other = await browser.newPage();
await other.goto("about:blank");
const refused = await other.evaluate(async (u) => {
  try { return (await fetch(`${u}api/jobs`, { method: "POST", mode: "no-cors" })).type; } catch { return "error"; }
}, app.url);
check(["opaque", "error"].includes(refused), `別のページからは読めない: ${refused}`);
// 画面の「終了」
await page.goto(app.url, { waitUntil: "domcontentloaded" });
await page.locator("#quit").click();
await page.waitForTimeout(800);
const yes = page.locator("dialog[open] button", { hasText: "終了" });
if (await yes.count()) await yes.first().click();
const code = await within(app.ended, 60_000);
check(code === 0, `「終了」で exe が自分で終わる(戻り値 ${code})`);
await browser.close();
if (code === null) { run(exe, ["--stop", "--force"], env); await within(app.ended, 60_000); }
check(run(exe, ["--status"], env).code === 1, "止めたあとは動いていない(--status が 1)");
finish();
