// Python なしの版の試験で使う道具(Node だけで動く。配らない)
import { spawn, spawnSync } from "node:child_process";
import { createInterface } from "node:readline";
import { createRequire } from "node:module";
import { mkdtempSync, mkdirSync, writeFileSync, readdirSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

export const WINDOWS = process.platform === "win32";
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

export function args() {
  const out = {};
  for (let i = 2; i < process.argv.length; i += 2) out[process.argv[i].replace(/^--/, "")] = process.argv[i + 1];
  return out;
}

let bad = 0;
export function check(ok, label) {
  console.log(ok ? "[OK]" : "[NG]", label);
  if (!ok) bad += 1;
  return ok;
}
export function finish() {
  console.log("結果:", bad ? `NG(${bad})` : "OK");
  process.exit(bad ? 1 : 0);
}

/** PACKAGING_TOOL_* を引き継がない環境。`PT_ROOT` は開発の箱で、exe とアプリの置き場所が別のとき */
export function cleanEnv(extra) {
  const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !k.startsWith("PACKAGING_TOOL_")));
  if (process.env.PT_ROOT) env.PACKAGING_TOOL_ROOT = process.env.PT_ROOT;
  return { ...env, PACKAGING_TOOL_QUIET: "1", ...extra };
}

/** 新しい一時の置き場所。取り込みは止める(共有へ見に行かない) */
export function freshLocal(name) {
  const local = mkdtempSync(join(tmpdir(), `pt_${name}_`));
  mkdirSync(join(local, "data"), { recursive: true });
  writeFileSync(join(local, "data", "user_config.json"), JSON.stringify({ auto_import_on_start: false }));
  return local;
}

/** ランチャーと同じ起こし方(ブラウザ版)。ready を待つ */
export async function startBrowser(exe, env) {
  const proc = spawn(resolve(exe), ["--browser", "--launcher-protocol", "1"], { env, stdio: ["ignore", "pipe", "ignore"] });
  const ended = new Promise((r) => proc.on("exit", (code) => r(code)));
  const ready = await new Promise((ok, ng) => {
    const limit = setTimeout(() => ng(new Error("ready が来ませんでした")), 300_000);
    createInterface({ input: proc.stdout }).on("line", (line) => {
      const event = JSON.parse(line);
      if (event.event === "ready") { clearTimeout(limit); ok(event); }
      if (event.event === "error") { clearTimeout(limit); ng(new Error(`起動できませんでした: ${line}`)); }
    });
    ended.then((code) => { clearTimeout(limit); ng(new Error(`ready の前に終わりました(${code})`)); });
  });
  return { proc, ended, ready, url: ready.url };
}

export function run(exe, list, env) {
  const r = spawnSync(resolve(exe), list, { env, timeout: 120_000, encoding: "utf8" });
  return { code: r.status, text: (r.stdout || "") + (r.stderr || "") };
}

export function within(promise, ms) {
  return Promise.race([promise, sleep(ms).then(() => null)]);
}

export async function ask(url, method, path, body) {
  const origin = url.replace(/\/$/, "");
  const r = await fetch(origin + path, {
    method, redirect: "manual", body: body === undefined ? undefined : JSON.stringify(body),
    headers: { Origin: origin, "Sec-Fetch-Site": "same-origin", ...(body === undefined ? {} : { "Content-Type": "application/json" }) },
  });
  const text = await r.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* 画面 */ }
  return { status: r.status, text, json };
}

/** プロセスの木(番号・親・名前) */
export function processes() {
  if (WINDOWS) {
    const r = spawnSync("powershell", ["-NoProfile", "-Command",
      "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId)|$($_.ParentProcessId)|$($_.CreationDate.Ticks)|$($_.Name)\" }"], { encoding: "utf8" });
    return r.stdout.split(/\r?\n/).map((l) => l.split("|")).filter((c) => c.length === 4)
      .map(([pid, parent, born, name]) => ({ pid: +pid, parent: +parent, born: BigInt(born || 0), name }));
  }
  return readdirSync("/proc").filter((n) => /^\d+$/.test(n)).flatMap((n) => {
    try {
      const text = readFileSync(`/proc/${n}/stat`, "utf8");
      const rest = text.slice(text.lastIndexOf(")") + 2).split(" ");
      return [{ pid: +n, parent: +rest[1], born: BigInt(rest[19]), name: text.slice(text.indexOf("(") + 1, text.lastIndexOf(")")) }];
    } catch { return []; }
  });
}

/** pid の子孫。Windows は番号を使い回すので、親より先に生まれたものは数えない */
export function children(pid) {
  const all = processes();
  const found = [];
  const queue = all.filter((p) => p.pid === pid);
  while (queue.length) {
    const parent = queue.pop();
    for (const p of all) {
      if (p.parent === parent.pid && p.born >= parent.born && !found.includes(p) && p.pid !== pid) { found.push(p); queue.push(p); }
    }
  }
  return found;
}

export function noPython(pid, when) {
  const names = children(pid).map((p) => p.name);
  check(!names.some((n) => /^(python|py)/i.test(n)), `${when}: Python を起こしていない(子: ${names.join(", ") || "なし"})`);
}

/** Playwright(PT_PLAYWRIGHT に入れたフォルダ。無ければ全体に入っているもの) */
export async function chromium() {
  const from = process.env.PT_PLAYWRIGHT ? join(resolve(process.env.PT_PLAYWRIGHT), "x.js") : import.meta.url;
  const { chromium: c } = createRequire(from)("playwright");
  return c.launch(process.env.PT_CHROMIUM ? { executablePath: process.env.PT_CHROMIUM } : {});
}

export function findLogs(folder, pattern) {
  return existsSync(folder) ? readdirSync(folder, { recursive: true }).filter((f) => pattern.test(f)).map((f) => join(folder, f)) : [];
}
