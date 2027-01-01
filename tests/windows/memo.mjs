// メモの未送信の変更を失わないこと: 打っている途中で --stop --force(force)/ 電源が切れた・落ちた(power)/ ポートが変わった(どちらも兼ねる)
//   node tests/windows/memo.mjs --exe <exe>
import { spawnSync } from "node:child_process";
import { args, check, finish, cleanEnv, freshLocal, startBrowser, run, ask, within, chromium, WINDOWS } from "./lib.mjs";

const { exe } = args();
const browser = await chromium();
for (const how of ["force", "power"]) {
  const env = cleanEnv({ PACKAGING_TOOL_LOCAL_DIR: freshLocal(`memo_${how}`) });
  const first = await startBrowser(exe, env);
  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  // 保存が届かない状態で打つ。控えは外枠へ送られる
  await page.route("**/api/memo/sheets/*/save*", (route) => route.abort());
  await page.goto(`${first.url}memo`, { waitUntil: "domcontentloaded" });
  await page.waitForSelector("#mView", { timeout: 60_000 });
  await page.waitForTimeout(1500);
  await page.locator("#mView").click({ position: { x: 20, y: 10 } });
  await page.keyboard.type(`控え${how}`);
  await page.keyboard.press("Enter");
  await page.waitForTimeout(1500); // 「最後の約1秒は除く」
  if (how === "force") check(run(exe, ["--stop", "--force"], env).code === 0, "force: 止めた");
  else if (WINDOWS) spawnSync("taskkill", ["/F", "/PID", String(first.proc.pid)]);
  else first.proc.kill("SIGKILL");
  await ctx.close(); // ブラウザの控え(localStorage)も捨てる
  await within(first.ended, 60_000);

  const second = await startBrowser(exe, env);
  const page2 = await (await browser.newContext()).newPage();
  await page2.goto(`${second.url}memo`, { waitUntil: "domcontentloaded" });
  await page2.waitForSelector("dialog[open]", { timeout: 60_000 });
  check((await page2.locator("dialog[open]").innerText()).includes("保存できなかった変更が残っています"), `${how}: 戻すかを訊く(${first.url} → ${second.url})`);
  await page2.locator("dialog[open] button", { hasText: "戻して保存する" }).click();
  await page2.waitForTimeout(2500);
  const list = (await ask(second.url, "GET", "/api/memo/sheets")).json;
  const cells = JSON.stringify((await ask(second.url, "GET", `/api/memo/sheets/${list.sheets[0].id}`)).json);
  check(cells.includes(`控え${how}`), `${how}: 打った字が残っている`);
  run(exe, ["--stop", "--force"], env);
  await within(second.ended, 60_000);
}
await browser.close();
finish();
