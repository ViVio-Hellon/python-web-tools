// 「試しに起動.bat」の一式が、写しだけで起動・停止できるか(元の設定と共有のファイルが1バイトも変わらない)
//   node tests/windows/trial.mjs --trial <一式のフォルダ>
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, readdirSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { args, check, finish, cleanEnv, sleep } from "./lib.mjs";

const trial = resolve(args().trial);
const work = mkdtempSync(join(tmpdir(), "pt_trial_"));
const [home, share] = [join(work, "home"), join(work, "share")];
mkdirSync(join(home, "PackagingTool", "data"), { recursive: true });
mkdirSync(share);
writeFileSync(join(share, "梱包資材マスタ.sqlite3"), "sample");
writeFileSync(join(home, "PackagingTool", "data", "user_config.json"), JSON.stringify({ master_db_dir: share, lot_db_dir: share, auto_import_on_start: false, lot_db2_files: { a: { b: 1 } } }));
const digest = () => JSON.stringify([join(home, "PackagingTool"), share].flatMap((d) => readdirSync(d, { recursive: true }).sort().map((f) => join(d, f))
  .filter((f) => statSync(f).isFile()).map((f) => [f, createHash("sha1").update(readFileSync(f)).digest("hex")])));
const before = digest();
const env = cleanEnv({ LOCALAPPDATA: home });
delete env.PACKAGING_TOOL_ROOT;
const bat = (list) => spawnSync("cmd.exe", ["/d", "/s", "/c", `""${join(trial, "試しに起動.bat")}" ${list}"`], { env, cwd: trial, stdio: ["ignore", "pipe", "pipe"], windowsVerbatimArguments: true, timeout: 600_000 });
const first = bat("--browser");
console.log(`試しに起動(戻り値 ${first.status})\n${new TextDecoder("shift_jis").decode(first.stdout)}${new TextDecoder("shift_jis").decode(first.stderr)}`);
let ready = false;
for (let i = 0; i < 60 && !ready; i += 1) { ready = bat("--status").status === 0; if (!ready) await sleep(2000); }
check(ready, "写しで起動して使えるようになった");
const stop = bat("--stop --force").status;
check(stop === 0, `止めた ${stop}`);
check(digest() === before, "元の設定と共有のファイルは変わっていない");
const copied = JSON.parse(readFileSync(join(trial, "試し用データ", "手元の写し", "PackagingTool", "data", "user_config.json"), "utf8"));
check(["master_db_dir", "lot_db_dir", "export_dir", "order_csv_dir", "log_dir"].every((k) => String(copied[k]).startsWith(join(trial, "試し用データ"))), `写しの置き場所は全部「試し用データ」の中 ${JSON.stringify(copied)}`);
check(copied.auto_import_on_start === false && copied.lot_db2_files?.a?.b === 1, "ほかの設定はそのまま");
finish();
