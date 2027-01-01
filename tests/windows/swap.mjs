// 前の版(4.9.10。ブラウザ版・Python)が動いたままの PC で、この版を起動・停止する
//   node tests/windows/swap.mjs --exe <exe> --app <4.9.10 のフォルダ> --python <python>
import { spawn } from "node:child_process";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { args, check, finish, cleanEnv, freshLocal, startBrowser, run, sleep, within } from "./lib.mjs";

const { exe, app, python } = args();
async function old() {
  const local = freshLocal("swap");
  const env = cleanEnv({ PACKAGING_TOOL_LOCAL_DIR: local });
  const proc = spawn(python, [join(resolve(app), "start_app.py"), "--no-browser"], { env: { ...env, PACKAGING_TOOL_ROOT: "" }, cwd: resolve(app), stdio: "ignore" });
  const ended = new Promise((r) => proc.on("exit", (code) => r(code ?? "止められた")));
  const runtime = join(local, "runtime");
  for (let i = 0; i < 240; i += 1) {
    await sleep(500);
    try {
      const lock = readdirSync(runtime).find((f) => f.endsWith(".lock") && JSON.parse(readFileSync(join(runtime, f), "utf8")).port);
      if (lock) break;
    } catch { /* まだ無い・書いている途中 */ }
  }
  await sleep(3000);
  check(proc.exitCode === null && existsSync(runtime), "前の版が動いている");
  return { env, ended };
}
const a = await old();
const now = await startBrowser(exe, a.env);
check((await within(a.ended, 10_000)) !== null, `この版を起動すると、前の版は終わる(いまは VER${now.ready.version})`);
check(run(exe, ["--status"], a.env).code === 0, "この版が使える");
check(run(exe, ["--stop"], a.env).code === 0, "止めた");
check((await within(now.ended, 30_000)) === 0, "exe が終わった");
const b = await old();
check(run(exe, ["--stop"], b.env).code === 0 && (await within(b.ended, 10_000)) !== null, "この版の --stop(stop.bat)で、動いている前の版も止まる");
finish();
