// Access の読み方(cscript → ADODB → ACE)。前の版(Python + pyodbc)が読んだ答えと、表・列・値・値の型が同じか
//   node tests/windows/access.mjs --bin <pt_access.exe> --dir <tools/access_compare.py --save が残したフォルダ>
import { DatabaseSync } from "node:sqlite";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { args, check, finish } from "./lib.mjs";

const { bin, dir } = args();
const work = mkdtempSync(join(tmpdir(), "置き場所 1_"));
const q = (n) => `"${n.replaceAll('"', '""')}"`;
function read(path) {
  const db = new DatabaseSync(path, { readOnly: true });
  const out = new Map();
  for (const { name } of db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").all()) {
    const cols = db.prepare(`PRAGMA table_info(${q(name)})`).all().map((c) => `${c.name}:${c.type}`);
    const names = cols.map((c) => q(c.slice(0, c.lastIndexOf(":"))));
    const rows = db.prepare(`SELECT ${names.map((c, i) => `typeof(${c}) || ' ' || quote(${c}) AS c${i}`).join(", ")} FROM ${q(name)}`).all();
    out.set(name, { cols, rows: rows.map((r) => Object.values(r).join(" | ")).sort() });
  }
  db.close();
  return out;
}
const files = readdirSync(dir).filter((f) => /\.(accdb|mdb)$/.test(f));
check(files.length === 2, `試験用の Access ${files.join(", ")}`);
for (const name of files) {
  const before = readFileSync(join(dir, name));
  const made = join(work, `${name}.out.sqlite3`);
  const r = spawnSync(resolve(bin), [resolve(dir, name), made], { encoding: "utf8", timeout: 600_000 });
  if (!check(r.status === 0, `${name} を読めた ${(r.stdout + r.stderr).trim()}`)) continue;
  const [want, got] = [read(join(dir, `${name}.sqlite3`)), read(made)];
  check([...want.keys()].join() === [...got.keys()].join(), `${name}: 表の名前 ${[...got.keys()]}`);
  for (const [t, w] of want) {
    const g = got.get(t) || { cols: [], rows: [] };
    const at = w.rows.findIndex((x, i) => x !== g.rows[i]);
    check(w.cols.join() === g.cols.join() && w.rows.length === g.rows.length && at < 0, `${name} の ${t}: ${w.rows.length} 行${at < 0 ? "" : ` 違い:\n  前 ${w.rows[at].slice(0, 400)}\n  今 ${(g.rows[at] || "").slice(0, 400)}`}`);
  }
  check(before.equals(readFileSync(join(dir, name))), `${name} を書き換えない`);
}
// Access でないファイルは、理由を言って断る
writeFileSync(join(work, "壊れ.accdb"), Buffer.concat([Buffer.from("\0\x01\0\0Standard ACE DB\0"), Buffer.alloc(5000, 120)]));
const broken = spawnSync(resolve(bin), [join(work, "壊れ.accdb"), join(work, "no.sqlite3")], { encoding: "utf8", timeout: 600_000 });
check(broken.status === 1 && /詳しく: ./.test(broken.stderr), `壊れたファイルは断る: ${broken.stderr.trim().slice(0, 300)}`);
finish();
