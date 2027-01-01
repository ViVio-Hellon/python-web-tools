// デスクトップ版(窓)を本当に起動して確かめる(Windows だけ)
//   node tests/windows/desktop.mjs --dir <配る形のフォルダ(資材ツール)>
// 画面が届く・待ち受けない・Python を起こさない・2つ目はすぐ終わる・stop.bat で自分で終わる・何も残らない
import { spawn, spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { args, check, finish, cleanEnv, freshLocal, children, processes, sleep, within, noPython, findLogs } from "./lib.mjs";

const dir = resolve(args().dir);
const exe = join(dir, "梱包資材総合ツール.exe");
const local = freshLocal("desktop");
const env = cleanEnv({ PACKAGING_TOOL_LOCAL_DIR: local });
const began = Date.now();
const app = spawn(exe, [], { env, cwd: dir, stdio: "ignore" });
const ended = new Promise((r) => app.on("exit", (code) => r(code)));

// 動作ログに「操作 GET /lot → 200」が出る = 窓 → 業務の処理 → 窓 が1周した
let seen = "";
while (!seen && Date.now() - began < 120_000 && app.exitCode === null) {
  for (const f of findLogs(join(local, "logs"), /packagingtool_.+_\d{8}\.log$/)) seen ||= (readFileSync(f, "utf8").match(/操作 GET \/(lot|selection|settings)\S* → 200/) || [""])[0];
  await sleep(300);
}
check(!!seen, `窓に画面が届いた(${((Date.now() - began) / 1000).toFixed(1)} 秒): ${seen}`);
const tree = [{ pid: app.pid, name: "exe" }, ...children(app.pid)];
noPython(app.pid, "窓");
const ports = spawnSync("netstat", ["-ano"], { encoding: "latin1" }).stdout.split(/\r?\n/).map((l) => l.trim().split(/\s+/))
  .filter((c) => c[0] === "TCP" && /^(0\.0\.0\.0|\[::\]):0$/.test(c[2]) && tree.some((p) => p.pid === +c[4]));
check(!ports.length, `待ち受けているプロセスが無い(調べたプロセス ${tree.length} 個)${ports.map((p) => p.join(" "))}`);
const second = spawn(exe, [], { env, cwd: dir, stdio: "ignore" });
check((await within(new Promise((r) => second.on("exit", r)), 30_000)) === 0 && app.exitCode === null, "2つ目はすぐ終わり、1つ目は動いたまま");
const stop = spawnSync("cmd", ["/c", "stop.bat"], { env: { ...env, STOP_NOPAUSE: "1" }, cwd: dir, timeout: 120_000 });
const code = await within(ended, 30_000);
check(stop.status === 0 && code === 0, `stop.bat で自分で終わる(stop.bat ${stop.status}・exe ${code})${stop.status ? stop.stdout : ""}`);
if (code === null) app.kill();
let left = [];
for (let i = 0; i < 20; i += 1) {
  const now = processes();
  left = tree.filter((p) => now.some((q) => q.pid === p.pid && q.born === p.born));
  if (!left.length) break;
  await sleep(1000);
}
check(!left.length, `残ったプロセスが無い ${left.map((p) => p.name)}`);
finish();
