/*
  設定画面の「保守」── テストロット(`packaging_tool/test_lots.py`)。

  種類(プリセット)を選んで値を直し、この PC だけのテストロット(TST0001 …)を作る。
  「まとめて確かめる」で、作ったロットを順に開いて資材選択の特殊モード(帯)が期待どおりかを並べる。
  判定はサーバが持つ(ロット検索から開くのと同じ道)。ここは並べるだけ。
*/

import { api } from "../api.js";
import { confirmBox } from "../askbox.js";
import { go } from "../nav.js";
import { toast, toastError } from "../toast.js";

const el = {};
let state = null;

function cell(text, cls) {
  const td = document.createElement("td");
  td.textContent = text === undefined || text === null ? "" : String(text);
  if (cls) td.className = cls;
  return td;
}

function button(label, cls, onClick) {
  const b = document.createElement("button");
  b.type = "button";
  b.className = `btn ${cls || ""}`;
  b.textContent = label;
  b.addEventListener("click", onClick);
  return b;
}

function preset() {
  return (state.presets || []).find((p) => p.key === el.tlPreset.value) || state.presets[0];
}

function fillFields() {
  const p = preset();
  if (!p) return;
  el.tlNote.textContent = `期待: ${p.expect_label} ── ${p.note}`;
  el.tlFields.replaceChildren(...state.fields.map((f) => {
    const wrap = document.createElement("label");
    wrap.className = "tl__field";
    const name = document.createElement("span");
    name.textContent = f.label;
    const input = document.createElement("input");
    input.className = "input";
    input.dataset.key = f.key;
    if (f.number) { input.type = "number"; input.step = "any"; }
    input.value = p.values[f.key] ?? "";
    wrap.append(name, input);
    return wrap;
  }));
}

function paintLots() {
  const results = new Map((state.results || []).map((r) => [r.lot_no, r]));
  el.tlLots.replaceChildren(...(state.lots || []).map((lot) => {
    const tr = document.createElement("tr");
    const r = results.get(lot.lot_no);
    const v = lot.values || {};
    const got = r ? (r.found ? `${r.kind_label} / 包装仕様NO ${r.spec || "(空)"}` : r.why) : "";
    const judge = cell(r ? (r.ok ? "OK" : "NG") : "", "t");
    if (r) judge.style.color = r.ok ? "var(--state-ok)" : "var(--state-error)";
    if (r) judge.style.fontWeight = "700";
    const ops = document.createElement("td");
    ops.className = "t";
    ops.append(
      button("資材選択で開く", "btn--nav", () => openLot(lot.lot_no)),
      button("確かめる", "", () => check(lot.lot_no)),
      button("消す", "btn--danger", () => remove(lot.lot_no)));
    tr.append(cell(lot.lot_no, "t"), cell(lot.name, "t"), cell(lot.expect_label, "t"), judge, cell(got, "t"), ops,
      cell(`${v.spec || "(空)"} / ${v.customer || ""}${v.ex ? " / EX" : ""}`, "t"),
      cell(`${v.material} ${v.temper} ${v.yoto} ${v.thickness}×${v.width}×${v.length} ${v.course}`, "t"));
    return tr;
  }));
  el.tlEmpty.hidden = (state.lots || []).length > 0;
  el.tlCheckAll.disabled = !(state.lots || []).length || !state.field_mode;
  el.tlMode.hidden = Boolean(state.field_mode);
}

function paint(next) {
  const keep = el.tlPreset.value;
  state = next;
  if (!el.tlPreset.options.length) {
    el.tlPreset.replaceChildren(...state.presets.map((p) => {
      const o = document.createElement("option");
      o.value = p.key;
      o.textContent = `${p.label}(期待: ${p.expect_label})`;
      return o;
    }));
    if (keep) el.tlPreset.value = keep;
    fillFields();
  }
  paintLots();
  if (next.message) toast(next.message, "ok");
}

async function create() {
  const values = {};
  for (const input of el.tlFields.querySelectorAll("input[data-key]")) values[input.dataset.key] = input.value;
  el.tlCreate.disabled = true;
  try {
    paint(await api.post("/api/settings/test-lots", { preset: el.tlPreset.value, values }));
  } catch (err) { toastError(err); } finally { el.tlCreate.disabled = false; }
}

async function check(lotNo) {
  el.tlCheckAll.disabled = true;
  try {
    paint(await api.post("/api/settings/test-lots/check", lotNo ? { lot_no: lotNo } : {}));
  } catch (err) { toastError(err); } finally { el.tlCheckAll.disabled = false; }
}

async function remove(lotNo) {
  if (!(await confirmBox(`テストロット ${lotNo} を消しますか?(この PC の手元の仕掛台帳からも消えます)`, { ok: "消す", danger: true }))) return;
  try {
    paint(await api.post(`/api/settings/test-lots/${encodeURIComponent(lotNo)}/delete`));
  } catch (err) { toastError(err); }
}

async function openLot(lotNo) {
  try {
    const res = await api.post(`/api/settings/test-lots/${encodeURIComponent(lotNo)}/open`);
    toast(res.message, "ok");
    go(res.next);
  } catch (err) { toastError(err); }
}

export function attach() {
  for (const id of ["tlPreset", "tlNote", "tlFields", "tlCreate", "tlCheckAll", "tlLots", "tlEmpty", "tlMode"]) {
    el[id] = document.getElementById(id);
  }
  if (!el.tlLots) return;
  el.tlPreset.addEventListener("change", fillFields);
  el.tlCreate.addEventListener("click", create);
  el.tlCheckAll.addEventListener("click", () => check(""));
  api.get("/api/settings/test-lots").then(paint).catch(toastError);
}
