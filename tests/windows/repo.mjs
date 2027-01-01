// リポジトリの作りの決まり(Python が入っていない・起動ファイルの文字コード・画面の決まり)
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { check, finish } from "./lib.mjs";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const files = execFileSync("git", ["-c", "core.quotepath=off", "ls-files"], { cwd: ROOT, encoding: "utf8" }).split("\n").filter(Boolean);
const read = (f) => readFileSync(join(ROOT, f));
check(!files.some((f) => /\.py[cow]?$|requirements\.txt$/.test(f)), `Python のファイルが無い ${files.filter((f) => /\.py/.test(f)).slice(0, 5)}`);

// cmd.exe と WSH は日本語の Windows の文字コード(CP932)で読む。改行は CRLF
const launch = files.filter((f) => /^[^/]+\.(bat|vbs)$/.test(f)).sort();
check(launch.join() === "Start.vbs,launcher_check.bat,launcher_stop.bat,start.bat,stop.bat", `起動ファイルはこの5本だけ: ${launch}`);
for (const f of [...launch, "tools/trial/試しに起動.bat", "scripts/make_shortcuts.vbs"]) {
  const raw = read(f);
  const text = new TextDecoder("shift_jis", { fatal: true }).decode(raw);
  check(text.includes("梱包資材総合ツール"), `${f}: CP932 で読める`);
  const latin = raw.toString("latin1");
  check(!/(^|[^\r])\n/.test(latin) && !/\r(?!\n)/.test(latin), `${f}: 改行は CRLF`);
  if (f.endsWith(".bat")) check(latin.indexOf("chcp 932") >= 0 && latin.indexOf("chcp 932") < latin.search(/[\x80-\xff]/), `${f}: 日本語より前に chcp 932`);
}
check(!/[^\x00-\x7f]/.test(read("scripts/make_dist.bat").toString("latin1")), "scripts/make_dist.bat は英数字だけ");
// PowerShell 5.1 は BOM が無いと CP932 で読む
for (const f of files.filter((x) => x.endsWith(".ps1") && /[^\x00-\x7f]/.test(read(x).toString("latin1")))) check(read(f).subarray(0, 3).toString("hex") === "efbbbf", `${f}: BOM がある`);

const screens = files.filter((f) => /^app\/(templates|static\/js)\//.test(f)).map((f) => [f, read(f).toString("utf8")]);
check(screens.length > 20, `画面のファイル ${screens.length} 本`);
const versioned = screens.filter(([, t]) => /VER ?\d+\.\d+\.\d+/.test(t.replace(/\{#[\s\S]*?#\}|\/\*[\s\S]*?\*\/|<!--[\s\S]*?-->|^\s*\/\/.*$|\s\/\/ .*$/gm, "")));
check(!versioned.length, `画面に版を直書きしない ${versioned.map(([f]) => f)}`);
const native = screens.filter(([, t]) => /(^|[^.\w])(window\.)?(alert|confirm|prompt)\(/m.test(t.replace(/\{#[\s\S]*?#\}|\/\*[\s\S]*?\*\/|^\s*\/\/.*$|\s\/\/ .*$/gm, "")));
check(!native.length, `ブラウザの窓(alert など)を使わない ${native.map(([f]) => f)}`);
const versions = [JSON.parse(read("config/app.json")).version, JSON.parse(read("src-tauri/tauri.conf.json")).version, read("src-tauri/Cargo.toml").toString().match(/^version = "([\d.]+)"/m)[1], read("README.md").toString().match(/VER([\d.]+)/)[1]];
check(new Set(versions).size === 1, `版がそろっている ${versions}`);
finish();
